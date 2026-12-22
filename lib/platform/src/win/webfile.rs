//! Local files (PDF, video, audio) in `WebView2`, with read access to that
//! one file only.
//!
//! `WebView2` could navigate to a `file:` URL, but a `file:` page may read
//! its siblings, and virtual host mapping
//! (`SetVirtualHostNameToFolderMapping`) serves a whole folder. Instead each
//! web view gets a private origin, `https://file-<id>.stencil.example`, whose
//! requests its `WebResourceRequested` handler answers from a [`Scope`]: the
//! file's own path serves the file (whole, or the byte range a media
//! element or the PDF viewer asks for), the root serves the media page for
//! video and audio ([`crate::webview::media_page`], as on macOS), and
//! everything else under the origin is refused. The app keeps seeing the
//! `file:` URL it loaded.
//!
//! Other local pages load as their `file:` URLs, but `WebView2` reads one that
//! names no encoding in the system's legacy one (windows-1252 under Western
//! locales) unless it spots UTF-8 early in the file: an HTML file saved as
//! UTF-8 without `<meta charset>` shows `·` as `Â·`. The same handler answers
//! such a page's document request with its bytes as UTF-8 ([`unnamed_utf8`]),
//! at the same URL.

use std::{
	fs::File,
	io::{Read, Seek, SeekFrom},
	path::PathBuf,
};

use windows::{
	Win32::{
		System::Com::{IStream, STGM_READ, STGM_SHARE_DENY_NONE},
		UI::Shell::{SHCreateMemStream, SHCreateStreamOnFileEx},
	},
	core::{HSTRING, PCWSTR},
};

use crate::WebViewId;

/// Most bytes one range answer carries: the media element and the PDF
/// viewer ask again for the rest, and a range is read on the window's
/// thread.
const PART: u64 = 2 << 20;

/// The largest local page [`unnamed_utf8`] reads, on the window's thread; a
/// bigger one loads as `WebView2` reads it.
const PAGE_MAX: u64 = 8 << 20;

/// The file a web view shows through its private origin.
pub struct Scope {
	/// `https://file-<id>.stencil.example/`.
	origin: String,
	/// The file.
	path:   PathBuf,
	/// The file's name as the URL's last path segment (percent-encoded).
	name:   String,
	/// The `file:` URL the app loaded.
	url:    String,
	/// The media page, for video and audio.
	page:   Option<String>,
}

/// What a request under the origin gets.
pub enum Answer {
	/// `200` with this HTML (the media page).
	Page(String),
	/// `200` with the whole file, streamed from disk.
	Whole {
		/// Its stream.
		stream: IStream,
		/// Its size.
		size:   u64,
		/// Its content type.
		mime:   &'static str,
	},
	/// `206` with bytes `start..start + bytes.len()` of `size`.
	Part {
		/// The first byte's offset.
		start: u64,
		/// The bytes.
		bytes: Vec<u8>,
		/// The file's size.
		size:  u64,
		/// Its content type.
		mime:  &'static str,
	},
	/// `200` with a local page's bytes, read as UTF-8 ([`unnamed_utf8`]).
	Utf8 {
		/// The bytes.
		bytes: Vec<u8>,
		/// Its content type, without a charset.
		mime:  &'static str,
	},
	/// `416`: the range lies past the end of a file of this size.
	Unsatisfiable(u64),
	/// `404`: not the file, or it cannot be read.
	Refused,
}

impl Answer {
	/// Status, reason, headers (CRLF-separated) and body.
	pub fn parts(self) -> (i32, &'static str, String, Option<IStream>) {
		match self {
			Self::Page(html) => {
				// SAFETY: copies the bytes into a new stream.
				let body = unsafe { SHCreateMemStream(Some(html.as_bytes())) };
				(200, "OK", format!("Content-Type: {}", stencil_filetype::mime::HTTP_TEXT_HTML), body)
			},
			Self::Whole { stream, size, mime } => (
				200,
				"OK",
				format!("Content-Type: {mime}\r\nContent-Length: {size}\r\nAccept-Ranges: bytes"),
				Some(stream),
			),
			Self::Part { start, bytes, size, mime } => {
				let end = start + bytes.len() as u64 - 1;
				let headers = format!(
					"Content-Type: {mime}\r\nContent-Length: {}\r\nContent-Range: bytes \
					 {start}-{end}/{size}\r\nAccept-Ranges: bytes",
					bytes.len()
				);
				// SAFETY: copies the bytes into a new stream.
				let body = unsafe { SHCreateMemStream(Some(&bytes)) };
				(206, "Partial Content", headers, body)
			},
			Self::Utf8 { bytes, mime } => {
				let headers =
					format!("Content-Type: {mime}; charset=utf-8\r\nContent-Length: {}", bytes.len());
				// SAFETY: copies the bytes into a new stream.
				let body = unsafe { SHCreateMemStream(Some(&bytes)) };
				(200, "OK", headers, body)
			},
			Self::Unsatisfiable(size) => {
				(416, "Range Not Satisfiable", format!("Content-Range: bytes */{size}"), None)
			},
			Self::Refused => (404, "Not Found", String::new(), None),
		}
	}
}

impl Scope {
	/// The scope of `url` for web view `id`: `None` unless it is a `file:`
	/// URL naming a local PDF, video or audio file. Any other local file (an
	/// HTML page above all) loads as the `file:` URL itself, as a browser
	/// opens it, its own page finding its stylesheets and scripts; served
	/// here it could only download ([`mime`]).
	pub fn of(id: WebViewId, url: &str) -> Option<Self> {
		let path = file_path(url)?;
		let address = url.split(['?', '#']).next().unwrap_or(url);
		let name = address
			.rsplit('/')
			.next()
			.filter(|n| !n.is_empty())?
			.to_owned();
		if mime(&name) == stencil_filetype::mime::APPLICATION_OCTET_STREAM {
			return None;
		}
		let origin = format!("https://file-{}.stencil.example/", id.0);
		let page = crate::webview::media_page(&format!("{origin}{name}"));
		Some(Self { origin, path, name, url: url.to_owned(), page })
	}

	/// The filter that routes the origin's requests to the handler.
	pub fn filter(id: WebViewId) -> HSTRING {
		HSTRING::from(format!("https://file-{}.stencil.example/*", id.0))
	}

	/// Whether `uri` is under web view `id`'s private origin (what
	/// [`Self::filter`] routes): a driven page's own filters route other
	/// requests through the same event.
	pub fn owns(id: WebViewId, uri: &str) -> bool {
		uri.strip_prefix("https://file-")
			.and_then(|rest| rest.strip_prefix(id.0.to_string().as_str()))
			.is_some_and(|rest| rest.starts_with(".stencil.example/"))
	}

	/// Where the web view navigates: the media page, else the file.
	pub fn start(&self) -> HSTRING {
		if self.page.is_some() {
			HSTRING::from(self.origin.as_str())
		} else {
			HSTRING::from(format!("{}{}", self.origin, self.name))
		}
	}

	/// The address the app sees for `source` (a page address under the
	/// origin reads as the `file:` URL it loaded).
	pub fn shown(&self, source: String) -> String {
		if source.starts_with(&self.origin) {
			self.url.clone()
		} else {
			source
		}
	}

	/// The answer to a request for `uri` with the `Range` header `range`.
	pub fn answer(&self, uri: &str, range: Option<&str>) -> Answer {
		let _span = tracing::trace_span!("webfile_answer", ranged = range.is_some()).entered();
		let Some(rest) = uri.strip_prefix(&self.origin) else {
			return Answer::Refused;
		};
		let rest = rest.split(['?', '#']).next().unwrap_or(rest);
		if rest.is_empty() {
			return self.page.clone().map_or(Answer::Refused, Answer::Page);
		}
		if rest != self.name {
			return Answer::Refused;
		}
		let mime = mime(&self.name);
		let size = match std::fs::metadata(&self.path) {
			Ok(metadata) => metadata.len(),
			Err(e) => {
				tracing::debug!(
					path = %self.path.display(),
					error = %e,
					"cannot stat the file shown in the web view"
				);
				return Answer::Refused;
			},
		};
		match range.map(|r| parse_range(r, size)) {
			None | Some(Range::Whole) => {
				let wide = HSTRING::from(self.path.as_os_str());
				// SAFETY: a NUL-terminated path; opens for reading, sharing
				// with every other reader and writer, creating nothing.
				let stream = unsafe {
					SHCreateStreamOnFileEx(
						PCWSTR(wide.as_ptr()),
						(STGM_READ | STGM_SHARE_DENY_NONE).0,
						0,
						false,
						None::<&IStream>,
					)
				};
				stream
					.inspect_err(|e| {
						tracing::debug!(
							path = %self.path.display(),
							error = %e,
							"cannot open the file shown in the web view"
						);
					})
					.map_or(Answer::Refused, |stream| Answer::Whole { stream, size, mime })
			},
			Some(Range::Bytes(start, end)) => {
				let len = (end - start + 1).min(PART);
				match read(&self.path, start, len) {
					Some(bytes) if !bytes.is_empty() => Answer::Part { start, bytes, size, mime },
					_ => Answer::Refused,
				}
			},
			Some(Range::Unsatisfiable) => Answer::Unsatisfiable(size),
		}
	}
}

/// The answer to the document request for `file:` URL `url` when its page
/// reads right only as UTF-8: an HTML or text file of at most [`PAGE_MAX`]
/// bytes that is valid UTF-8 and names no encoding (no `<meta charset>`).
/// `None` leaves the request to `WebView2`, which also honors a BOM.
pub fn unnamed_utf8(url: &str) -> Option<Answer> {
	use stencil_filetype::FileType;
	let path = file_path(url)?;
	let kind = FileType::from_name(path.file_name()?.as_encoded_bytes())?;
	let mime = match kind {
		FileType::Html => stencil_filetype::mime::TEXT_HTML,
		FileType::PlainText => stencil_filetype::mime::TEXT_PLAIN,
		_ => return None,
	};
	let mut file = File::open(&path).ok()?;
	let size = file.metadata().ok()?.len();
	if size > PAGE_MAX {
		return None;
	}
	let mut bytes = Vec::with_capacity(usize::try_from(size).ok()?);
	file.read_to_end(&mut bytes).ok()?;
	let named = kind == FileType::Html && names_charset(&bytes);
	(std::str::from_utf8(&bytes).is_ok() && !named).then_some(Answer::Utf8 { bytes, mime })
}

/// Whether `html` names its encoding: a `<meta charset>`, or a `<meta
/// http-equiv>` whose Content-Type carries one.
fn names_charset(html: &[u8]) -> bool {
	let find = |hay: &[u8], needle: &[u8]| {
		hay.windows(needle.len())
			.position(|w| w.eq_ignore_ascii_case(needle))
	};
	let mut rest = html;
	while let Some(at) = find(rest, b"<meta") {
		let tag = &rest[at..];
		let end = tag.iter().position(|&b| b == b'>').unwrap_or(tag.len());
		if find(&tag[..end], b"charset").is_some() {
			return true;
		}
		rest = &tag[end..];
	}
	false
}

/// `len` bytes of `path` from `start` (fewer at its end).
fn read(path: &std::path::Path, start: u64, len: u64) -> Option<Vec<u8>> {
	let failed = |e: &std::io::Error| {
		tracing::debug!(path = %path.display(), error = %e, "cannot read the file range");
	};
	let mut file = File::open(path).inspect_err(failed).ok()?;
	file.seek(SeekFrom::Start(start)).inspect_err(failed).ok()?;
	let mut bytes = Vec::with_capacity(usize::try_from(len).ok()?);
	file
		.take(len)
		.read_to_end(&mut bytes)
		.inspect_err(failed)
		.ok()?;
	Some(bytes)
}

/// A `Range` header, resolved against a file of `size` bytes.
#[derive(Debug, PartialEq, Eq)]
enum Range {
	/// No usable range (several, or malformed): the whole file.
	Whole,
	/// Bytes `.0..=.1`.
	Bytes(u64, u64),
	/// Past the end.
	Unsatisfiable,
}

/// Parses `bytes=a-b`, `bytes=a-` and `bytes=-n` (one range only).
fn parse_range(header: &str, size: u64) -> Range {
	let Some(spec) = header.trim().strip_prefix("bytes=") else {
		return Range::Whole;
	};
	if spec.contains(',') {
		return Range::Whole;
	}
	let Some((a, b)) = spec.split_once('-') else {
		return Range::Whole;
	};
	let (a, b) = (a.trim(), b.trim());
	let last = size.saturating_sub(1);
	let parsed = match (a.parse::<u64>(), b.parse::<u64>()) {
		(Ok(a), Ok(b)) if a <= b => Some((a, b.min(last))),
		(Ok(a), Err(_)) if b.is_empty() => Some((a, last)),
		(Err(_), Ok(n)) if a.is_empty() && n > 0 => Some((size.saturating_sub(n), last)),
		_ => return Range::Whole,
	};
	match parsed {
		Some((a, b)) if size > 0 && a < size && a <= b => Range::Bytes(a, b),
		_ => Range::Unsatisfiable,
	}
}

/// Serve only playable media and PDF inline; other files must not become active
/// web content.
fn mime(name: &str) -> &'static str {
	use stencil_filetype::FileType;
	FileType::from_name(name.as_bytes())
		.filter(|&kind| kind == FileType::Pdf || crate::webview::media_tag(kind).is_some())
		.map_or(stencil_filetype::mime::APPLICATION_OCTET_STREAM, FileType::mime)
}

/// The local path a `file:` URL names: `file:///C:/a%20b.pdf` →
/// `C:\a b.pdf`, `file://server/share/x` → `\\server\share\x`.
fn file_path(url: &str) -> Option<PathBuf> {
	let rest = url
		.get(..7)
		.filter(|s| s.eq_ignore_ascii_case("file://"))
		.map(|_| &url[7..])?;
	let rest = rest.split(['?', '#']).next().unwrap_or(rest);
	let decoded = stencil_encoding::percent::decode_strict(rest.as_bytes())?;
	let decoded = std::str::from_utf8(&decoded).ok()?;
	let path = match decoded.strip_prefix('/') {
		// `file:///C:/…`: a drive path.
		Some(local) => local.replace('/', "\\"),
		// `file://localhost/C:/…` or `file://server/share/…`.
		None => match decoded.split_once('/') {
			Some((host, local)) if host.eq_ignore_ascii_case("localhost") => local.replace('/', "\\"),
			Some(_) => format!("\\\\{}", decoded.replace('/', "\\")),
			None => return None,
		},
	};
	Some(PathBuf::from(path))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn file_urls_name_drive_and_share_paths() {
		assert_eq!(
			file_path("file:///C:/Users/a/My%20Report.pdf"),
			Some(PathBuf::from(r"C:\Users\a\My Report.pdf"))
		);
		assert_eq!(
			file_path("file://server/share/clip.mp4"),
			Some(PathBuf::from(r"\\server\share\clip.mp4"))
		);
		assert_eq!(file_path("file://localhost/D:/x.mp3"), Some(PathBuf::from(r"D:\x.mp3")));
		assert_eq!(file_path("file:///C:/bad%+a.pdf"), None);
		assert_eq!(file_path("file:///C:/bad%ff.pdf"), None);
		assert_eq!(file_path("https://example.com/a.pdf"), None);
	}

	#[test]
	fn ranges_resolve_against_the_size() {
		assert_eq!(parse_range("bytes=0-", 100), Range::Bytes(0, 99));
		assert_eq!(parse_range("bytes=10-19", 100), Range::Bytes(10, 19));
		assert_eq!(parse_range("bytes=90-200", 100), Range::Bytes(90, 99));
		assert_eq!(parse_range("bytes=-10", 100), Range::Bytes(90, 99));
		assert_eq!(parse_range("bytes=100-", 100), Range::Unsatisfiable);
		assert_eq!(parse_range("bytes=0-1,5-6", 100), Range::Whole);
	}

	#[test]
	fn only_the_file_and_its_page_are_served() {
		let dir = std::env::temp_dir().join(format!("stencil-webfile-{}", std::process::id()));
		std::fs::create_dir_all(&dir).expect("temp dir");
		let file = dir.join("clip one.mp4");
		std::fs::write(&file, b"0123456789").expect("write");
		std::fs::write(dir.join("secret.txt"), b"no").expect("write");
		let url = format!(
			"file:///{}",
			file
				.to_string_lossy()
				.replace('\\', "/")
				.replace(' ', "%20")
		);
		let scope = Scope::of(WebViewId(7), &url).expect("a file URL");
		let origin = "https://file-7.stencil.example/";
		assert!(
			matches!(scope.answer(origin, None), Answer::Page(p) if p.contains("clip%20one.mp4"))
		);
		assert!(matches!(
			scope.answer(&format!("{origin}clip%20one.mp4"), Some("bytes=2-4")),
			Answer::Part { start: 2, ref bytes, size: 10, .. } if bytes == b"234"
		));
		assert!(matches!(scope.answer(&format!("{origin}secret.txt"), None), Answer::Refused));
		assert!(matches!(scope.answer(&format!("{origin}../secret.txt"), None), Answer::Refused));
		assert_eq!(scope.shown(format!("{origin}clip%20one.mp4")), url);
		assert!(
			Scope::of(WebViewId(7), "file:///C:/site/index.html").is_none(),
			"an HTML page loads as its file: URL, never served as a download"
		);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn only_unnamed_utf8_pages_are_answered_as_utf8() {
		let dir = std::env::temp_dir().join(format!("stencil-webfile-utf8-{}", std::process::id()));
		std::fs::create_dir_all(&dir).expect("temp dir");
		let url = |name: &str, bytes: &[u8]| {
			std::fs::write(dir.join(name), bytes).expect("write");
			format!("file:///{}", dir.join(name).to_string_lossy().replace('\\', "/"))
		};
		let page = "<!doctype html><p>a · b</p>".as_bytes();
		assert!(matches!(
			unnamed_utf8(&url("page.html", page)),
			Some(Answer::Utf8 { ref bytes, mime: "text/html" }) if bytes == page
		));
		assert!(matches!(
			unnamed_utf8(&url("note.txt", "a · b".as_bytes())),
			Some(Answer::Utf8 { mime: "text/plain", .. })
		));
		let declared = url("declared.html", b"<META Charset=\"windows-1252\"><p>caf\xe9</p>");
		assert!(unnamed_utf8(&declared).is_none(), "a page naming its encoding keeps it");
		let equiv = r#"<meta http-equiv="Content-Type" content="text/html; charset=utf-8"><p>·</p>"#;
		assert!(unnamed_utf8(&url("equiv.html", equiv.as_bytes())).is_none());
		assert!(unnamed_utf8(&url("legacy.html", b"<p>caf\xe9</p>")).is_none(), "not UTF-8");
		assert!(unnamed_utf8(&url("clip.mp4", b"0123")).is_none(), "not a page");
		assert!(unnamed_utf8("https://example.com/page.html").is_none());
		let _ = std::fs::remove_dir_all(&dir);
	}
}
