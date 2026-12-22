//! WASAPI loopback capture from the default render endpoint.

use std::{
	ptr, slice,
	thread::JoinHandle,
	time::{Duration, Instant},
};

use flume::{Receiver, RecvTimeoutError, Sender};
use stencil_thread::{Builder, Qos};
use windows::{
	Win32::{
		Foundation::ERROR_NOT_FOUND,
		Media::{
			Audio::{
				AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED,
				AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_SHAREMODE_SHARED,
				AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
				AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient,
				IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
				WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
			},
			KernelStreaming::{SPEAKER_FRONT_LEFT, SPEAKER_FRONT_RIGHT, WAVE_FORMAT_EXTENSIBLE},
			Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
		},
		System::Com::{
			CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
			CoUninitialize,
		},
	},
	core::{Error, PWSTR},
};

use super::{
	AudioError, Captured, Deliver, SystemCapture, capture_stopped, no_device, start_failure,
};

const AUDIO_RATE: u32 = SystemCapture::RATE;
const AUDIO_CHANNELS: u16 = SystemCapture::CHANNELS;

const POLL: Duration = Duration::from_millis(10);
const CHECK_DEFAULT: Duration = Duration::from_secs(1);
const REOPEN_GRACE: Duration = Duration::from_secs(5);
/// 200 ms, all of it read on every poll: it adds no delay, and a poll this
/// late still loses nothing.
const BUFFER_100NS: i64 = 2_000_000;
// Twenty milliseconds of silence, reused for silent packets of any length.
const SILENCE: &[f32] = &[0.0; AUDIO_RATE as usize / 50 * AUDIO_CHANNELS as usize];

const SAMPLE_BYTES: u16 = size_of::<f32>() as u16;
const BLOCK_ALIGN: u16 = SAMPLE_BYTES * AUDIO_CHANNELS;
const FORMAT: WAVEFORMATEXTENSIBLE = WAVEFORMATEXTENSIBLE {
	Format:        WAVEFORMATEX {
		wFormatTag:      WAVE_FORMAT_EXTENSIBLE as u16,
		nChannels:       AUDIO_CHANNELS,
		nSamplesPerSec:  AUDIO_RATE,
		nAvgBytesPerSec: AUDIO_RATE * BLOCK_ALIGN as u32,
		nBlockAlign:     BLOCK_ALIGN,
		wBitsPerSample:  8 * SAMPLE_BYTES,
		cbSize:          (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
	},
	Samples:       WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 8 * SAMPLE_BYTES },
	dwChannelMask: SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT,
	SubFormat:     KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
};

/// Windows supports WASAPI loopback; the current endpoint is checked on open.
pub(super) const fn available() -> bool {
	true
}

/// Starts sharing the default speakers; dropping the capture stops its thread.
///
/// Returns a failure if no render device is available or WASAPI cannot start.
pub(super) fn open(mut deliver: Deliver) -> Result<Recording, AudioError> {
	let (stop, stopped) = flume::bounded(1);
	let (ready, started) = flume::bounded(1);
	let thread = Builder::new("stencil-audio-capture", Qos::Interactive)
		.spawn(move || {
			let _priority = stencil_thread::audio();
			let (_apartment, devices, stream) = match setup() {
				Ok(setup) => setup,
				Err(failure) => {
					let _ = ready.send(Err(failure));
					return;
				},
			};
			if ready.send(Ok(())).is_ok()
				&& let Err(error) = record(&devices, stream, &mut deliver, &stopped)
			{
				let error = if error.code() == ERROR_NOT_FOUND.to_hresult() {
					no_device()
				} else {
					capture_stopped(&error)
				};
				deliver(Captured::Failed(error));
			}
		})
		.map_err(|error| start_failure(&error))?;
	let capture = Recording { stop, thread: Some(thread) };
	started.recv().map_err(|error| start_failure(&error))??;
	Ok(capture)
}

/// Owns the WASAPI worker and signals it to stop on drop.
pub(super) struct Recording {
	stop:   Sender<()>,
	thread: Option<JoinHandle<()>>,
}

impl Drop for Recording {
	fn drop(&mut self) {
		let _ = self.stop.try_send(());
		if let Some(thread) = self.thread.take()
			&& thread.join().is_err()
		{
			tracing::warn!("the Windows sound capture thread panicked");
		}
	}
}

/// Balances this thread's MTA initialization after releasing its COM
/// interfaces.
struct Apartment;

impl Drop for Apartment {
	fn drop(&mut self) {
		// SAFETY: this thread initialized COM successfully, and its clients have
		// been dropped.
		unsafe { CoUninitialize() };
	}
}

fn setup() -> Result<(Apartment, IMMDeviceEnumerator, Stream), AudioError> {
	// SAFETY: this is a dedicated thread, with no COM objects yet.
	unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
		.ok()
		.map_err(|e| start_failure(&e))?;
	let apartment = Apartment;
	// SAFETY: COM is initialized on this thread; the enumerator is not
	// aggregated.
	let devices = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
		.map_err(|error| start_failure(&error))?;
	let endpoint = Endpoint::get(&devices).map_err(|error| {
		if error.code() == ERROR_NOT_FOUND.to_hresult() {
			no_device()
		} else {
			start_failure(&error)
		}
	})?;
	let stream = endpoint.open().map_err(|error| start_failure(&error))?;
	Ok((apartment, devices, stream))
}

fn record(
	devices: &IMMDeviceEnumerator,
	mut stream: Stream,
	deliver: &mut Deliver,
	stop: &Receiver<()>,
) -> Result<(), Error> {
	loop {
		let next = match stream.poll(devices, deliver, stop) {
			Ok(Some(endpoint)) => Some(endpoint),
			Ok(None) => return Ok(()),
			Err(error) if endpoint_lost(&error) => None,
			Err(error) => return Err(error),
		};
		drop(stream);
		let deadline = Instant::now() + REOPEN_GRACE;
		let mut endpoint = next.map_or_else(|| Endpoint::get(devices), Ok);
		stream = loop {
			match endpoint.and_then(Endpoint::open) {
				Ok(stream) => break stream,
				Err(error) if endpoint_lost(&error) => {
					let remaining = deadline.saturating_duration_since(Instant::now());
					if remaining.is_zero() {
						return Err(error);
					}
					if !wait(stop, remaining.min(CHECK_DEFAULT)) {
						return Ok(());
					}
					endpoint = Endpoint::get(devices);
				},
				Err(error) => return Err(error),
			}
		};
	}
}

fn endpoint_lost(error: &Error) -> bool {
	let code = error.code();
	code == AUDCLNT_E_DEVICE_INVALIDATED
		|| code == AUDCLNT_E_RESOURCES_INVALIDATED
		|| code == ERROR_NOT_FOUND.to_hresult()
}

fn wait(stop: &Receiver<()>, duration: Duration) -> bool {
	matches!(stop.recv_timeout(duration), Err(RecvTimeoutError::Timeout))
}

/// The endpoint id allocation is owned by the caller of `IMMDevice::GetId`.
struct EndpointId(PWSTR);

impl EndpointId {
	fn as_wide(&self) -> &[u16] {
		// SAFETY: GetId returned a NUL-terminated UTF-16 string, owned until
		// drop.
		unsafe { self.0.as_wide() }
	}
}

impl Drop for EndpointId {
	fn drop(&mut self) {
		// SAFETY: Windows allocated this id with the COM task allocator.
		unsafe { CoTaskMemFree(Some(self.0.as_ptr().cast_const().cast())) };
	}
}

struct Endpoint {
	device: IMMDevice,
	id:     EndpointId,
}

impl Endpoint {
	fn get(devices: &IMMDeviceEnumerator) -> Result<Self, Error> {
		// SAFETY: the enumerator and endpoint are used only on the capture
		// thread's MTA.
		unsafe {
			let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
			let id = EndpointId(device.GetId()?);
			Ok(Self { device, id })
		}
	}

	fn open(self) -> Result<Stream, Error> {
		let silence = Silence::play(&self.device)?;
		// SAFETY: the endpoint is live on this apartment. FORMAT is a complete
		// WAVEFORMATEXTENSIBLE header and shared mode requires zero periodicity.
		unsafe {
			let client: IAudioClient = self.device.Activate(CLSCTX_ALL, None)?;
			client.Initialize(
				AUDCLNT_SHAREMODE_SHARED,
				AUDCLNT_STREAMFLAGS_LOOPBACK
					| AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
					| AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
				BUFFER_100NS,
				0,
				ptr::from_ref(&FORMAT).cast(),
				None,
			)?;
			let packets = client.GetService()?;
			client.Start()?;
			Ok(Stream { id: self.id, packets, client, silence })
		}
	}
}

/// Silence played to the captured endpoint. Loopback delivers nothing while no
/// app plays, which would starve the listener at every pause and glue the end
/// of one sound to the start of the next.
struct Silence {
	client: IAudioClient,
	buffer: IAudioRenderClient,
	frames: u32,
}

impl Silence {
	fn play(device: &IMMDevice) -> Result<Self, Error> {
		// SAFETY: the endpoint is live on this apartment. FORMAT is a complete
		// WAVEFORMATEXTENSIBLE header and shared mode requires zero periodicity.
		let silence = unsafe {
			let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
			client.Initialize(
				AUDCLNT_SHAREMODE_SHARED,
				AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
				BUFFER_100NS,
				0,
				ptr::from_ref(&FORMAT).cast(),
				None,
			)?;
			let frames = client.GetBufferSize()?;
			let buffer = client.GetService()?;
			Self { client, buffer, frames }
		};
		silence.refill()?;
		// SAFETY: the client is initialized and its first buffer is filled.
		unsafe { silence.client.Start() }?;
		Ok(silence)
	}

	/// Tops the stream up to its whole buffer.
	fn refill(&self) -> Result<(), Error> {
		// SAFETY: the interfaces are used on this thread only. The buffer is
		// asked for no more than its free frames, and the silent flag makes
		// WASAPI ignore the bytes left unwritten in it.
		unsafe {
			let free = self.frames - self.client.GetCurrentPadding()?;
			if free != 0 {
				self.buffer.GetBuffer(free)?;
				self
					.buffer
					.ReleaseBuffer(free, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
			}
		}
		Ok(())
	}
}

impl Drop for Silence {
	fn drop(&mut self) {
		// SAFETY: this thread initialized the client, and no buffer is held.
		let _ = unsafe { self.client.Stop() };
	}
}

struct Stream {
	id:      EndpointId,
	packets: IAudioCaptureClient,
	client:  IAudioClient,
	silence: Silence,
}

impl Stream {
	fn poll(
		&self,
		devices: &IMMDeviceEnumerator,
		deliver: &mut Deliver,
		stop: &Receiver<()>,
	) -> Result<Option<Endpoint>, Error> {
		let mut check = Instant::now() + CHECK_DEFAULT;
		while wait(stop, POLL) {
			self.silence.refill()?;
			self.drain(deliver)?;
			let now = Instant::now();
			if now >= check {
				let endpoint = Endpoint::get(devices)?;
				if endpoint.id.as_wide() != self.id.as_wide() {
					return Ok(Some(endpoint));
				}
				check = now + CHECK_DEFAULT;
			}
		}
		Ok(None)
	}

	fn drain(&self, deliver: &mut Deliver) -> Result<(), Error> {
		loop {
			let (mut data, mut frames, mut flags) = (ptr::null_mut(), 0, 0);
			// SAFETY: the capture interface and all its buffers are used on this
			// thread.
			unsafe {
				self
					.packets
					.GetBuffer(&mut data, &mut frames, &mut flags, None, None)
			}?;
			if frames == 0 {
				return Ok(());
			}
			let mut len = frames as usize * AUDIO_CHANNELS as usize;
			if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
				while len != 0 {
					let chunk = len.min(SILENCE.len());
					deliver(Captured::Samples(&SILENCE[..chunk]));
					len -= chunk;
				}
			} else {
				// SAFETY: WASAPI provides `frames` initialized frames in the
				// negotiated aligned, interleaved stereo f32 format up to
				// ReleaseBuffer.
				let interleaved = unsafe { slice::from_raw_parts(data.cast::<f32>(), len) };
				deliver(Captured::Samples(interleaved));
			}
			// SAFETY: releases exactly the number of frames just acquired on this
			// thread.
			unsafe { self.packets.ReleaseBuffer(frames) }?;
		}
	}
}

impl Drop for Stream {
	fn drop(&mut self) {
		// SAFETY: this thread started the client, and no buffer is being read.
		let _ = unsafe { self.client.Stop() };
	}
}
