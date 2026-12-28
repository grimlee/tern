//! Desktop services beyond the compositor. Opening goes through the
//! freedesktop command line tool every desktop ships (`xdg-open`); a missing
//! tool reports [`HostError::Failed`] with what is missing. The settings
//! portal, the notification server and the file manager (revealing) are
//! spoken to over one session bus connection, served by a thread of its own
//! ([`Desktop`]), which the host holds and which closes it once dropped.
//! Nothing here blocks the event loop on something that waits for the user.

#[cfg(feature = "notifications")]
use std::{borrow::Cow, collections::HashMap};
use std::{
	future::{Future, poll_fn},
	io::ErrorKind,
	num::NonZeroUsize,
	path::{Path, PathBuf},
	pin::Pin,
	process::{Command, Stdio},
	sync::Arc,
	task::Poll,
	time::Duration,
};

use futures_core::Stream as _;
use stencil_thread::{Builder, Qos};
use zbus::{
	Connection, MatchRule, Message as BusMessage, MessageStream, OwnedVariant, Variant,
	connection::Builder as BusBuilder, message::Type as MessageType,
};

#[cfg(feature = "notifications")]
use super::associations::is_theme_icon_size;
use super::{
	payload::file_uri,
	shared::{DesktopSettings, Message, Waker},
};
use crate::HostError;
#[cfg(feature = "notifications")]
use crate::{AppIdentity, Event, Notification, app_identity};

/// The settings portal's bus name.
const PORTAL: &str = "org.freedesktop.portal.Desktop";
/// The settings portal's object.
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
/// The settings portal's interface.
const SETTINGS: &str = "org.freedesktop.portal.Settings";
/// The settings followed, by namespace and key.
const FOLLOWED: [(&str, &str); 5] = [
	("org.freedesktop.appearance", "color-scheme"),
	("org.freedesktop.appearance", "accent-color"),
	("org.freedesktop.appearance", "contrast"),
	("org.gnome.desktop.interface", "enable-animations"),
	("org.gnome.desktop.interface", "gtk-enable-primary-paste"),
];
/// The notification server's bus name and interface.
#[cfg(feature = "notifications")]
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
/// The notification server's object.
#[cfg(feature = "notifications")]
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
/// The longest a call on the bus may take.
const TIMEOUT: Duration = Duration::from_secs(5);
/// The file manager's bus name and interface.
const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
/// The file manager's object.
const FILE_MANAGER_PATH: &str = "/org/freedesktop/FileManager1";

/// Starts `program` with `args` detached (reaped by a thread), without the
/// CPU renderer's software GL ([`crate::software_gl::scrub`]): what it opens
/// (a browser, a file manager) draws on the GPU.
fn spawn(program: &str, args: &[&str]) -> Result<(), HostError> {
	let mut child = crate::software_gl::scrub(&mut Command::new(program))
		.args(args)
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.spawn()
		.map_err(|err| {
			tracing::warn!(program, error = %err, "cannot start a program");
			HostError::Failed(format!("{program}: {err}"))
		})?;
	let reaped = Builder::new("stencil-reap", Qos::Background).spawn(move || {
		let started = std::time::Instant::now();
		match child.wait() {
			Ok(status) => {
				tracing::debug!(
					status = %status,
					elapsed = ?started.elapsed(),
					"detached program finished"
				);
			},
			Err(err) => tracing::warn!(error = %err, "cannot wait for a detached program"),
		}
	});
	match reaped {
		Ok(_) => tracing::debug!(program, "detached program started"),
		Err(err) => tracing::warn!(program, error = %err, "cannot start the reaper thread"),
	}
	Ok(())
}

/// Opens `url` with its scheme's handler (`xdg-open`); text without a
/// scheme is refused rather than run.
pub fn open_url(url: &str) -> Result<(), HostError> {
	let scheme = url.split_once(':').map(|(scheme, _)| scheme);
	if !scheme.is_some_and(|s| {
		!s.is_empty()
			&& s
				.chars()
				.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
	}) {
		return Err(HostError::Failed(stencil_i18n::tr!("shell.not_url", url = url)));
	}
	spawn("xdg-open", &[url])
}

/// Opens `path` with its default app (`xdg-open`).
pub fn open_path(path: &Path) -> Result<(), HostError> {
	if !path.exists() {
		return Err(HostError::Failed(stencil_i18n::tr!(
			"shell.missing_file",
			path = path.to_string_lossy()
		)));
	}
	spawn("xdg-open", &[&path.to_string_lossy()])
}

/// Shows `path` selected in the file manager, asked over the session bus by
/// `desktop`'s thread ([`show_item`]); without one (no session bus) opens
/// its folder instead.
pub fn reveal_path(desktop: Option<&Desktop>, path: &Path) -> Result<(), HostError> {
	if !path.exists() {
		return Err(HostError::Failed(stencil_i18n::tr!(
			"shell.missing_file",
			path = path.to_string_lossy()
		)));
	}
	let path = std::path::absolute(path)
		.map_err(|err| HostError::Failed(format!("{}: {err}", path.display())))?;
	let asked =
		desktop.is_some_and(|desktop| desktop.requests.send(Request::Reveal(path.clone())).is_ok());
	if asked { Ok(()) } else { open_folder(&path) }
}

/// Opens the folder holding `path` (`xdg-open`): revealing without a file
/// manager on the session bus.
fn open_folder(path: &Path) -> Result<(), HostError> {
	spawn("xdg-open", &[&path.parent().unwrap_or(path).to_string_lossy()])
}

/// Asks the file manager on `conn` to show absolute `path` selected in its
/// folder (`org.freedesktop.FileManager1.ShowItems`), on the I/O runtime so
/// the desktop's thread goes on serving while a file manager starts. Opens
/// the folder instead when no file manager answers on the bus; one that
/// takes past [`TIMEOUT`] to start is left to show the item itself.
fn show_item(conn: &Connection, path: PathBuf) {
	let conn = conn.clone();
	stencil_os::io(Qos::User).spawn(async move {
		let uri = file_uri(&path);
		// No startup notification id: the call carries no user activation.
		let body = (&[uri.as_str()][..], "");
		let shown = conn
			.call_method(Some(FILE_MANAGER), FILE_MANAGER_PATH, Some(FILE_MANAGER), "ShowItems", &body)
			.await;
		match shown {
			Ok(_) => tracing::debug!("the file manager shows a revealed item"),
			Err(zbus::Error::InputOutput(error)) if error.kind() == ErrorKind::TimedOut => {
				tracing::debug!("the file manager is slow to show a revealed item");
			},
			Err(error) => {
				tracing::debug!(%error, "no file manager on the session bus: opening the folder");
				if let Err(error) = open_folder(&path) {
					tracing::warn!(%error, "cannot open a revealed item's folder");
				}
			},
		}
	});
}

/// The desktop's settings, notifications and file manager on the session
/// bus, over one connection served by a thread of its own
/// (`stencil-desktop`), which closes it and ends once this is dropped.
pub struct Desktop {
	/// To the thread.
	requests: flume::Sender<Request>,
}

/// What the windows ask of the desktop's thread.
enum Request {
	/// Post the notification from the window.
	#[cfg(feature = "notifications")]
	Notify(u64, Notification),
	/// Close this process's notification with this id.
	#[cfg(feature = "notifications")]
	Close(String),
	/// Show this absolute path selected in the file manager.
	Reveal(PathBuf),
}

impl Desktop {
	/// Starts the thread, which reads the desktop's settings from the
	/// settings portal (color scheme, accent color, contrast, GNOME's
	/// animation switch as reduced motion and its middle-click paste switch)
	/// and then follows their changes; each change reaches the windows
	/// through `waker` as [`Message::Settings`]. `None` when it cannot start.
	pub fn start(waker: &Arc<Waker>) -> Option<Self> {
		let (requests, inbox) = flume::unbounded();
		let waker = Arc::clone(waker);
		match Builder::new("stencil-desktop", Qos::User).spawn(move || serve(waker, &inbox)) {
			Ok(_) => Some(Self { requests }),
			Err(error) => {
				tracing::warn!(%error, "cannot start the desktop services thread");
				None
			},
		}
	}

	/// Posts `notification` from window `window`, replacing this process's
	/// notification with the same id. A click (on it or an action) comes
	/// back as [`Event::NotificationClicked`].
	///
	/// # Errors
	/// [`HostError::Failed`] without a session bus.
	#[cfg(feature = "notifications")]
	pub fn notify(&self, window: u64, notification: &Notification) -> Result<(), HostError> {
		self
			.requests
			.send(Request::Notify(window, notification.clone()))
			.map_err(|_| HostError::Failed(stencil_i18n::tr!("desktop_error.no_dbus").into_owned()))
	}

	/// Closes this process's notification `id`, if it is showing.
	#[cfg(feature = "notifications")]
	pub fn remove_notification(&self, id: &str) {
		let _ = self.requests.send(Request::Close(id.to_owned()));
	}
}

/// What woke the desktop's thread.
enum Wake {
	/// The windows: a request, or an error once the [`Desktop`] is dropped.
	Request(Result<Request, flume::RecvError>),
	/// The bus: a signal followed, or `None` once the connection closed.
	Bus(Option<zbus::Result<BusMessage>>),
}

/// Waits on the calling thread for `future`, a call or a wait on the bus.
/// The connection's own work (reading its socket) runs on the I/O runtime
/// it was built on.
fn wait<F: Future>(future: F) -> F::Output {
	pollster::block_on(future)
}

/// Waits for the windows' next request or the next signal followed,
/// whichever comes first.
fn next(inbox: &flume::Receiver<Request>, streams: &mut [MessageStream]) -> Wake {
	let mut request = inbox.recv_async();
	wait(poll_fn(|cx| {
		if let Poll::Ready(request) = Pin::new(&mut request).poll(cx) {
			return Poll::Ready(Wake::Request(request));
		}
		for stream in &mut *streams {
			if let Poll::Ready(message) = Pin::new(stream).poll_next(cx) {
				return Poll::Ready(Wake::Bus(message));
			}
		}
		Poll::Pending
	}))
}

/// The signals of `interface` on object `path`; `None` (logged) when the
/// bus refuses to send them.
fn follow(conn: &Connection, interface: &'static str, path: &'static str) -> Option<MessageStream> {
	MatchRule::builder()
		.msg_type(MessageType::Signal)
		.interface(interface)
		.path(path)
		.build()
		.and_then(|rule| wait(MessageStream::for_match_rule(rule, conn, NonZeroUsize::new(16))))
		.map_err(|error| tracing::debug!(interface, %error, "cannot follow a desktop service"))
		.ok()
}

/// The desktop's thread: connects to the session bus, follows the settings
/// portal and the notification server and serves the windows' requests
/// until the [`Desktop`] is dropped or the bus goes away (the reveals left
/// then open their folders: [`open_unrevealed`]).
fn serve(waker: Arc<Waker>, inbox: &flume::Receiver<Request>) {
	let conn = {
		// The connection's tasks and timers run on the shared I/O runtime.
		let _runtime = stencil_os::io(Qos::User).enter();
		wait(BusBuilder::session().method_timeout(TIMEOUT).build())
	};
	let conn = match conn {
		Ok(conn) => conn,
		Err(error) => {
			tracing::debug!(%error, "no desktop settings or notifications: no session D-Bus");
			open_unrevealed(inbox);
			return;
		},
	};
	let mut state = State::new(waker);
	// Followed before the settings are read, so no change is missed.
	let mut streams: Vec<MessageStream> = [
		follow(&conn, SETTINGS, PORTAL_PATH),
		#[cfg(feature = "notifications")]
		follow(&conn, NOTIFICATIONS, NOTIFICATIONS_PATH),
	]
	.into_iter()
	.flatten()
	.collect();
	state.read_settings(&conn);
	loop {
		match next(inbox, &mut streams) {
			#[cfg(feature = "notifications")]
			Wake::Request(Ok(Request::Notify(window, notification))) => {
				state.notify(&conn, window, &notification);
			},
			#[cfg(feature = "notifications")]
			Wake::Request(Ok(Request::Close(id))) => state.close(&conn, &id),
			Wake::Request(Ok(Request::Reveal(path))) => show_item(&conn, path),
			Wake::Request(Err(_)) => break,
			Wake::Bus(Some(Ok(message))) => state.handle(&message),
			Wake::Bus(Some(Err(error))) => {
				tracing::debug!(%error, "the desktop services' connection failed");
			},
			Wake::Bus(None) => {
				tracing::debug!("the session D-Bus closed: the desktop services ended");
				open_unrevealed(inbox);
				return;
			},
		}
	}
	drop(streams);
	if let Err(error) = wait(conn.close()) {
		tracing::debug!(%error, "cannot close the desktop services' connection");
	}
}

/// Opens the folders of the reveals asked for while the desktop's thread
/// ended without a session bus; the ones asked later find the thread gone
/// and open theirs themselves ([`reveal_path`]).
fn open_unrevealed(inbox: &flume::Receiver<Request>) {
	for request in inbox.drain() {
		match request {
			Request::Reveal(path) => {
				if let Err(error) = open_folder(&path) {
					tracing::warn!(%error, "cannot open a revealed item's folder");
				}
			},
			#[cfg(feature = "notifications")]
			Request::Notify(..) | Request::Close(_) => {},
		}
	}
}

/// What the desktop's thread holds.
struct State {
	/// The event loop's waker.
	waker:    Arc<Waker>,
	/// The desktop's settings as last read.
	settings: DesktopSettings,
	/// This process's notifications showing, by the server's id: the window
	/// that posted each and the app's id for it.
	#[cfg(feature = "notifications")]
	shown:    HashMap<u32, (u64, String)>,
	/// The last notification found no server to show it (logged once).
	#[cfg(feature = "notifications")]
	unserved: bool,
}

impl State {
	/// Nothing read or shown yet.
	fn new(waker: Arc<Waker>) -> Self {
		Self {
			waker,
			settings: DesktopSettings::default(),
			#[cfg(feature = "notifications")]
			shown: HashMap::new(),
			#[cfg(feature = "notifications")]
			unserved: false,
		}
	}

	/// Reads the settings followed and hands the windows what differs from
	/// the defaults.
	fn read_settings(&mut self, conn: &Connection) {
		for (namespace, key) in FOLLOWED {
			let read = wait(conn.call_method(
				Some(PORTAL),
				PORTAL_PATH,
				Some(SETTINGS),
				"Read",
				&(namespace, key),
			))
			.and_then(|reply| reply.body().deserialize::<OwnedVariant>());
			match read {
				Ok(value) => apply_setting(&mut self.settings, namespace, key, &value),
				Err(error) => tracing::debug!(key, %error, "cannot read a portal setting"),
			}
		}
		if self.settings != DesktopSettings::default() {
			tracing::debug!("desktop settings read from the settings portal");
			self.waker.send(Message::Settings(self.settings));
		}
	}

	/// Handles a signal followed: a setting changed, a notification clicked
	/// or closed.
	fn handle(&mut self, message: &BusMessage) {
		let header = message.header();
		let (Some(interface), Some(member)) = (header.interface(), header.member()) else {
			return;
		};
		let body = message.body();
		match (interface.as_str(), member.as_str()) {
			(SETTINGS, "SettingChanged") => {
				let Ok((namespace, key, value)) = body.deserialize::<(&str, &str, Variant<'_>)>()
				else {
					return;
				};
				let before = self.settings;
				apply_setting(&mut self.settings, namespace, key, &value);
				if self.settings != before {
					tracing::debug!(key, "desktop setting changed");
					self.waker.send(Message::Settings(self.settings));
				}
			},
			// Sent just before `ActionInvoked` (Desktop Notifications 1.2):
			// the token of the click, with which the window may take focus.
			#[cfg(feature = "notifications")]
			(NOTIFICATIONS, "ActivationToken") => {
				let Ok((server, token)) = body.deserialize::<(u32, &str)>() else {
					return;
				};
				if self.shown.contains_key(&server) && !token.is_empty() {
					self.waker.send(Message::ActivationToken(token.to_owned()));
				}
			},
			#[cfg(feature = "notifications")]
			(NOTIFICATIONS, "ActionInvoked") => {
				let Ok((server, action)) = body.deserialize::<(u32, &str)>() else {
					return;
				};
				if let Some((window, id)) = self.shown.get(&server) {
					let action = (action != "default").then(|| action.to_owned());
					let clicked = Event::NotificationClicked { id: id.clone(), action };
					self.waker.send(Message::Event(*window, clicked));
				}
			},
			#[cfg(feature = "notifications")]
			(NOTIFICATIONS, "NotificationClosed") => {
				if let Ok((server, _reason)) = body.deserialize::<(u32, u32)>() {
					self.shown.remove(&server);
				}
			},
			_ => {},
		}
	}

	/// The server's id of this process's notification `id`, if it shows.
	#[cfg(feature = "notifications")]
	fn server_id(&self, id: &str) -> Option<u32> {
		self
			.shown
			.iter()
			.find_map(|(server, (_, shown))| (shown == id).then_some(*server))
	}

	/// Posts `notification` from window `window`, in place of this
	/// process's notification with the same id. It is opened with a click
	/// (the `default` action, "Open") or answered with one of its actions.
	#[cfg(feature = "notifications")]
	fn notify(&mut self, conn: &Connection, window: u64, notification: &Notification) {
		let replaces = self.server_id(&notification.id).unwrap_or(0);
		let body = notify_body(app_identity(), replaces, notification);
		let posted = wait(conn.call_method(
			Some(NOTIFICATIONS),
			NOTIFICATIONS_PATH,
			Some(NOTIFICATIONS),
			"Notify",
			&body,
		))
		.and_then(|reply| reply.body().deserialize::<u32>());
		match posted {
			Ok(server) => {
				self.shown.remove(&replaces);
				self.shown.insert(server, (window, notification.id.clone()));
				self.unserved = false;
			},
			Err(error) if !self.unserved => {
				tracing::warn!(%error, "no notification server: notifications are not shown");
				self.unserved = true;
			},
			Err(_) => {},
		}
	}

	/// Closes this process's notification `id`, if it is showing.
	#[cfg(feature = "notifications")]
	fn close(&mut self, conn: &Connection, id: &str) {
		let Some(server) = self.server_id(id) else {
			return;
		};
		self.shown.remove(&server);
		let closed = wait(conn.call_method(
			Some(NOTIFICATIONS),
			NOTIFICATIONS_PATH,
			Some(NOTIFICATIONS),
			"CloseNotification",
			&server,
		));
		if let Err(error) = closed {
			tracing::debug!(%error, "cannot close a notification");
		}
	}
}

/// Wire arguments of `org.freedesktop.Notifications.Notify`:
/// `(app_name, replaces_id, app_icon, summary, body, actions, hints,
/// expire_timeout)`.
#[cfg(feature = "notifications")]
type NotifyBody<'a> = (
	&'a str,
	u32,
	&'a str,
	String,
	&'a str,
	Vec<Cow<'a, str>>,
	HashMap<&'static str, Variant<'a>>,
	i32,
);

/// Builds the `org.freedesktop.Notifications.Notify` payload for `notification`
/// posted by `app` (replacing `replaces`, or `0` for a new one).
///
/// The `desktop-entry` hint links the notification to `<app.id>.desktop`, and
/// `app_icon` names the themed icon installed under `app.id` when `app` ships
/// an installable theme-size PNG; expiry is left to the server (`-1`).
#[cfg(feature = "notifications")]
fn notify_body<'a>(
	app: &'a AppIdentity,
	replaces: u32,
	notification: &'a Notification,
) -> NotifyBody<'a> {
	let summary = match &notification.subtitle {
		Some(subtitle) => format!("{} — {subtitle}", notification.title),
		None => notification.title.clone(),
	};
	let open = stencil_i18n::tr!("notification.open");
	let mut actions = Vec::with_capacity(2 + notification.actions.len() * 2);
	actions.push(Cow::Borrowed("default"));
	actions.push(open);
	for action in &notification.actions {
		actions.push(Cow::Borrowed(action.id.as_str()));
		actions.push(Cow::Borrowed(action.label.as_str()));
	}
	let mut hints = HashMap::from([
		("urgency", Variant::from(1_u8)),
		("sender-pid", Variant::from(i64::from(std::process::id()))),
	]);
	if !app.id.is_empty() {
		hints.insert("desktop-entry", Variant::from(app.id.as_str()));
	}
	if notification.silent {
		hints.insert("suppress-sound", Variant::from(true));
	}
	let has_theme_icon = app
		.icon
		.is_some_and(|icon| icon.png.iter().any(|&(size, _)| is_theme_icon_size(size)));
	let icon = if has_theme_icon && !app.id.is_empty() {
		app.id.as_str()
	} else {
		""
	};
	(app.name.as_str(), replaces, icon, summary, notification.body.as_str(), actions, hints, -1_i32)
}

/// Applies one portal setting's `value` (inside as many variants as the
/// portal wraps it in) to `settings`.
fn apply_setting(settings: &mut DesktopSettings, namespace: &str, key: &str, value: &Variant<'_>) {
	let mut value = value;
	while let Variant::Variant(inner) = value {
		value = inner;
	}
	match (namespace, key, value) {
		("org.freedesktop.appearance", "color-scheme", Variant::U32(scheme)) => {
			settings.dark = *scheme == 1;
		},
		("org.freedesktop.appearance", "contrast", Variant::U32(contrast)) => {
			settings.increase_contrast = *contrast == 1;
		},
		("org.freedesktop.appearance", "accent-color", Variant::Structure(color)) => {
			if let [Variant::F64(r), Variant::F64(g), Variant::F64(b)] = color.fields()
				&& [r, g, b].iter().all(|c| (0.0..=1.0).contains(*c))
			{
				let (r, g, b) = (*r as f32, *g as f32, *b as f32);
				settings.accent = Some(stencil_color::Rgba::new(r, g, b, 1.0));
			}
		},
		("org.gnome.desktop.interface", "enable-animations", Variant::Bool(on)) => {
			settings.reduce_motion = !on;
		},
		("org.gnome.desktop.interface", "gtk-enable-primary-paste", Variant::Bool(on)) => {
			settings.middle_paste_off = !on;
		},
		_ => {},
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// `value` inside a variant, as the portal's `Read` wraps it.
	fn boxed(value: Variant<'static>) -> Variant<'static> {
		Variant::Variant(Box::new(value))
	}

	#[test]
	fn portal_values_set_the_settings() {
		let mut settings = DesktopSettings::default();
		let appearance = "org.freedesktop.appearance";
		let interface = "org.gnome.desktop.interface";
		apply_setting(&mut settings, appearance, "color-scheme", &boxed(Variant::from(1_u32)));
		assert!(settings.dark);
		apply_setting(&mut settings, appearance, "color-scheme", &Variant::from(2_u32));
		assert!(!settings.dark, "2 prefers light");
		let accent = boxed(Variant::from((0.25_f64, 0.5_f64, 1.0_f64)));
		apply_setting(&mut settings, appearance, "accent-color", &accent);
		assert_eq!(settings.accent, Some(stencil_color::Rgba::new(0.25, 0.5, 1.0, 1.0)));
		apply_setting(&mut settings, interface, "enable-animations", &Variant::from(false));
		assert!(settings.reduce_motion);
		let paste_off = boxed(Variant::from(false));
		apply_setting(&mut settings, interface, "gtk-enable-primary-paste", &paste_off);
		assert!(settings.middle_paste_off);
		apply_setting(&mut settings, interface, "gtk-enable-primary-paste", &Variant::from(true));
		assert!(!settings.middle_paste_off);
	}

	#[test]
	fn portal_contrast_changes_do_not_change_color_scheme() {
		let mut settings = DesktopSettings { dark: true, ..DesktopSettings::default() };
		let appearance = "org.freedesktop.appearance";
		apply_setting(&mut settings, appearance, "contrast", &Variant::from(1_u32));
		assert!(settings.increase_contrast);
		assert!(settings.dark);
		apply_setting(&mut settings, appearance, "contrast", &Variant::from(0_u32));
		assert!(!settings.increase_contrast);
		assert!(settings.dark);
		apply_setting(&mut settings, appearance, "contrast", &Variant::from("invalid"));
		assert!(!settings.increase_contrast);
	}

	#[test]
	fn only_urls_with_a_scheme_open() {
		assert!(matches!(open_url("/etc/passwd"), Err(HostError::Failed(_))));
		assert!(matches!(open_url(":nothing"), Err(HostError::Failed(_))));
	}

	#[cfg(feature = "notifications")]
	mod notify_tests {
		use super::*;
		use crate::{AppIcon, BundleConfig, NotificationAction};

		const ICON: AppIcon = AppIcon { png: &[(64, b"png")], icns: &[], ico: &[] };

		type WireNotify =
			(String, u32, String, String, String, Vec<String>, HashMap<String, OwnedVariant>, i32);

		fn identity(id: &str, icon: Option<&'static AppIcon>) -> AppIdentity {
			AppIdentity {
				id: id.to_owned(),
				name: "Example".to_owned(),
				icon,
				bundle: BundleConfig::DEFAULT,
			}
		}

		fn round_trip(body: &NotifyBody<'_>) -> WireNotify {
			let msg = BusMessage::method_call(NOTIFICATIONS_PATH, "Notify")
				.interface(NOTIFICATIONS)
				.build(body)
				.expect("Notify payload serializes");
			assert_eq!(msg.body().signature(), "susssasa{sv}i");
			msg.body()
				.deserialize::<WireNotify>()
				.expect("Notify payload deserializes")
		}

		#[test]
		fn notify_carries_app_icon_and_desktop_entry_over_dbus() {
			let app = identity("com.example.app", Some(&ICON));
			let notification = Notification {
				id:       "pane:1".to_owned(),
				title:    "Build failed".to_owned(),
				subtitle: Some("workspace".to_owned()),
				body:     "Exit code 1".to_owned(),
				actions:  vec![NotificationAction {
					id:     "retry".to_owned(),
					label:  "Retry".to_owned(),
					unlock: false,
				}],
				silent:   true,
				channel:  None,
			};
			let (app_name, replaces, app_icon, summary, text, actions, hints, expiry) =
				round_trip(&notify_body(&app, 7, &notification));
			assert_eq!(app_name, "Example");
			assert_eq!(replaces, 7);
			assert_eq!(app_icon, "com.example.app");
			assert_eq!(summary, "Build failed — workspace");
			assert_eq!(text, "Exit code 1");
			assert_eq!(actions, [
				"default",
				stencil_i18n::tr!("notification.open").as_ref(),
				"retry",
				"Retry",
			]);
			assert_eq!(
				hints
					.get("desktop-entry")
					.and_then(|v| <&str>::try_from(v).ok()),
				Some("com.example.app")
			);
			assert_eq!(hints.get("urgency").and_then(|v| u8::try_from(v).ok()), Some(1));
			assert_eq!(
				hints.get("sender-pid").and_then(|v| i64::try_from(v).ok()),
				Some(i64::from(std::process::id()))
			);
			assert_eq!(
				hints
					.get("suppress-sound")
					.and_then(|v| bool::try_from(v).ok()),
				Some(true)
			);
			assert_eq!(expiry, -1);
		}

		#[test]
		fn notify_omits_icon_without_installable_png_and_desktop_entry_without_id() {
			const EMPTY_ICON: AppIcon = AppIcon { png: &[], icns: &[], ico: &[] };
			const UNINSTALLABLE_ICON: AppIcon =
				AppIcon { png: &[(1024, b"png")], icns: &[], ico: &[] };

			let notification = Notification {
				id: "pane:2".to_owned(),
				title: "Done".to_owned(),
				body: "Finished".to_owned(),
				..Notification::default()
			};

			for icon in [None, Some(&EMPTY_ICON), Some(&UNINSTALLABLE_ICON)] {
				let app = identity("com.example.tool", icon);
				let (_, _, app_icon, summary, _, _, hints, _) =
					round_trip(&notify_body(&app, 0, &notification));
				assert_eq!(app_icon, "");
				assert_eq!(summary, "Done");
				assert_eq!(
					hints
						.get("desktop-entry")
						.and_then(|v| <&str>::try_from(v).ok()),
					Some("com.example.tool")
				);
				assert!(!hints.contains_key("suppress-sound"));
			}

			let no_id = identity("", Some(&ICON));
			let (_, _, app_icon, _, _, _, hints, _) =
				round_trip(&notify_body(&no_id, 0, &notification));
			assert_eq!(app_icon, "");
			assert!(!hints.contains_key("desktop-entry"));
		}
	}
}
