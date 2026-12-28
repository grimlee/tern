use bytes::Bytes;
use stencil_av::VideoPlayer;
use stencil_editor::{av::VideoTexture, media::AnimationStream};
use stencil_image::PremulBitmap;
use stencil_thread::{Qos, blocking};
use stencil_ui::{Document, ImageKey, NodeId, gfx};

use super::{Slide, Tern, deck::Media, failed, publish, watched};

/// Video frames that may arrive without a window frame between them. More
/// mean the window is minimized or suspended, where no tick can pause it.
const UNSEEN: u32 = 30;

impl Slide {
	fn bitmap(ui: &mut Document, owner: NodeId, bitmap: PremulBitmap, still: bool) -> Self {
		let size = gfx::Size::new(bitmap.width as f32, bitmap.height as f32);
		let data = gfx::ImageData {
			width:  bitmap.width,
			height: bitmap.height,
			format: gfx::ImageFormat::Rgba8Premul,
			bytes:  bitmap.into_bytes(),
		};
		let key = if still {
			ui.add_mipmapped_image_for(owner, data)
		} else {
			ui.add_image_for(owner, data)
		};
		Self { key, size }
	}
}

impl From<VideoTexture> for Slide {
	fn from(texture: VideoTexture) -> Self {
		Self { key: texture.key, size: texture.size }
	}
}

pub(super) enum Playback {
	Animation { key: ImageKey, stream: Box<AnimationStream<Bytes>> },
	Video { player: VideoPlayer, seq: u64, texture: VideoTexture, playing: bool, unseen: u32 },
}

pub(super) fn start(ui: &mut Document, owner: NodeId, media: Media) -> (Slide, Option<Playback>) {
	match media {
		Media::Still(bitmap) => (Slide::bitmap(ui, owner, bitmap, true), None),
		Media::Animated { first, stream } => {
			let slide = Slide::bitmap(ui, owner, first, false);
			(slide, Some(Playback::Animation { key: slide.key, stream }))
		},
		Media::Video { player, seq, first } => {
			let texture = VideoTexture::upload(ui, owner, None, first);
			(texture.into(), Some(Playback::Video { player, seq, texture, playing: false, unseen: 0 }))
		},
	}
}

pub(super) fn stop(playback: Option<Playback>) {
	if let Some(Playback::Video { player, .. }) = playback {
		// Some native backends join their decode thread on drop.
		if let Err(error) = blocking::run(Qos::Utility, move || drop(player)) {
			tracing::warn!(%error, "could not offload video shutdown");
		}
	}
}

pub(super) fn tick(app: &mut Tern) {
	let playing = !app.ui.reduced_motion && watched(app);
	match &mut app.desktop.background.playback {
		Some(Playback::Video { player, playing: running, unseen, .. }) => {
			*unseen = 0;
			if *running != playing {
				*running = playing;
				if playing {
					player.play();
				} else {
					player.pause();
				}
			}
		},
		Some(Playback::Animation { key, stream }) if playing => match stream.tick(&mut app.ui) {
			Ok(Some(bitmap)) => {
				let region = gfx::ImageRegion {
					x:      0,
					y:      0,
					width:  bitmap.width,
					height: bitmap.height,
				};
				app.ui
					.update_image(*key, region, &bitmap.into_bytes(), region.width as usize * 4);
			},
			Ok(None) => {},
			Err(error) => {
				app.desktop.background.playback = None;
				failed(&mut app.ui, &error);
			},
		},
		_ => {},
	}
}

pub(in crate::view) fn video_ready(app: &mut Tern) {
	let watched = !app.ui.reduced_motion && watched(app);
	let background = &mut app.desktop.background;
	let Some(Playback::Video { player, seq, texture, playing, unseen }) = &mut background.playback
	else {
		return;
	};
	if !*playing {
		return;
	}
	if !watched || *unseen >= UNSEEN {
		// A window out of sight may get no tick: the next one plays on.
		*playing = false;
		player.pause();
		return;
	}
	if let Some((next, image)) = player.latest_frame()
		&& next != *seq
		&& let Some(frame) = &mut background.frame
	{
		*seq = next;
		*unseen += 1;
		*texture = VideoTexture::upload(&mut app.ui, app.stage.root(), Some(*texture), image);
		if frame.current.key != texture.key {
			frame.current = (*texture).into();
			publish(app);
		}
	}
}
