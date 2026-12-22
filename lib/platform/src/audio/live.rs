//! Pull-based playback of interleaved PCM.

use super::AudioError;

/// Fills every sample in an interleaved PCM period. Return `false` on the last
/// period; its samples still play out.
pub type Fill = Box<dyn FnMut(&mut [f32]) -> bool + Send>;

/// Pulls PCM as the device needs it, until the fill finishes or this is
/// dropped.
#[derive(Debug)]
pub struct LiveOutput {
	#[cfg(not(target_arch = "wasm32"))]
	output: native::Output,
	#[cfg(target_arch = "wasm32")]
	output: super::web::Output,
}

impl LiveOutput {
	/// Starts playback at `sample_rate` Hz with `channels` interleaved channels.
	/// `fill` supplies each entire period with samples in `[-1.0, 1.0]`.
	/// With `silent`, samples are pulled at playback pace but not played.
	/// Browsers can require this to be called from a user gesture.
	///
	/// # Errors
	/// The output thread or browser audio could not start.
	pub fn start(
		sample_rate: u32,
		channels: u16,
		silent: bool,
		fill: Fill,
	) -> Result<Self, AudioError> {
		#[cfg(not(target_arch = "wasm32"))]
		let output = native::Output::start(sample_rate, channels, silent, fill)?;
		#[cfg(target_arch = "wasm32")]
		let output = super::web::Output::start(sample_rate.max(1), channels.max(1), silent, fill)?;
		Ok(Self { output })
	}

	/// Whether the fill finished and its final samples have played out.
	pub fn finished(&self) -> bool {
		self.output.finished()
	}
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
	use std::{
		sync::{
			Arc,
			atomic::{AtomicBool, Ordering},
		},
		thread::{self, JoinHandle},
		time::{Duration, Instant},
	};

	use stencil_thread::{Builder, Qos};

	use super::{AudioError, Fill};
	use crate::audio::{AudioSink, open_sink};

	#[derive(Debug, Default)]
	struct State {
		stop:     AtomicBool,
		finished: AtomicBool,
	}

	/// Owns the PCM worker and its stop flag.
	#[derive(Debug)]
	pub(super) struct Output {
		state:  Arc<State>,
		worker: Option<JoinHandle<()>>,
	}

	impl Output {
		/// Starts the worker that pulls samples and writes them to the sink.
		pub(super) fn start(
			sample_rate: u32,
			channels: u16,
			silent: bool,
			fill: Fill,
		) -> Result<Self, AudioError> {
			let sink = open_sink(sample_rate, channels, silent);
			let state = Arc::new(State::default());
			let worker_state = Arc::clone(&state);
			let worker = Builder::new("stencil-audio-live", Qos::Interactive)
				.spawn(move || play(sink, fill, &worker_state))
				.map_err(|err| {
					AudioError::Failed(format!("failed to spawn live audio thread: {err}"))
				})?;
			Ok(Self { state, worker: Some(worker) })
		}

		/// Whether the last period has drained.
		pub(super) fn finished(&self) -> bool {
			self.state.finished.load(Ordering::Acquire)
		}
	}

	impl Drop for Output {
		fn drop(&mut self) {
			self.state.stop.store(true, Ordering::Relaxed);
			if let Some(worker) = self.worker.take()
				&& worker.thread().id() != thread::current().id()
			{
				let _ = worker.join();
			}
		}
	}

	fn play(mut sink: Box<dyn AudioSink>, mut fill: Fill, state: &State) {
		let _priority = stencil_thread::audio();
		let frames = (sink.sample_rate() as usize / 100).max(1);
		let mut samples = vec![0.0; frames * usize::from(sink.channels())];
		let mut written = 0;
		sink.resume();
		while !state.stop.load(Ordering::Relaxed) {
			let more = fill(&mut samples);
			if state.stop.load(Ordering::Relaxed) {
				return;
			}
			if let Err(err) = sink.write_f32(&samples) {
				tracing::warn!(%err, "live audio output stopped");
				return;
			}
			written += frames as u64;
			if !more {
				let deadline = Instant::now() + Duration::from_millis(200);
				while !state.stop.load(Ordering::Relaxed)
					&& Instant::now() < deadline
					&& sink.played_frames() < written
				{
					thread::sleep(Duration::from_millis(2));
				}
				drop(sink);
				state
					.finished
					.store(!state.stop.load(Ordering::Relaxed), Ordering::Release);
				return;
			}
		}
	}
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
	use std::time::{Duration, Instant};

	use super::LiveOutput;

	#[test]
	fn silent_output_pulls_until_dropped() {
		let (tx, rx) = flume::bounded(8);
		let output = LiveOutput::start(
			48_000,
			2,
			true,
			Box::new(move |samples| {
				samples.fill(0.0);
				let _ = tx.try_send(());
				true
			}),
		)
		.expect("silent output should start");
		let deadline = Instant::now() + Duration::from_secs(1);
		for _ in 0..6 {
			rx.recv_deadline(deadline)
				.expect("silent output should keep pulling samples");
		}
		drop(output);
		let _ = rx.try_iter().count();
		assert_eq!(rx.try_recv(), Err(flume::TryRecvError::Disconnected));
	}

	#[test]
	fn silent_output_finishes_without_pulling_past_the_last_period() {
		let (tx, rx) = flume::unbounded();
		let mut calls = 0;
		let output = LiveOutput::start(
			48_000,
			2,
			true,
			Box::new(move |samples| {
				samples.fill(0.0);
				calls += 1;
				let _ = tx.send(calls);
				calls < 6
			}),
		)
		.expect("silent output should start");
		let deadline = Instant::now() + Duration::from_secs(1);
		for period in 1..=6 {
			assert_eq!(rx.recv_deadline(deadline), Ok(period));
		}
		while !output.finished() && Instant::now() < deadline {
			std::thread::sleep(Duration::from_millis(1));
		}
		assert!(output.finished());
		drop(output);
		assert_eq!(rx.try_recv(), Err(flume::TryRecvError::Disconnected));
	}
}
