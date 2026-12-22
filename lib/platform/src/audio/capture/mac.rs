//! Speaker capture on its own `ScreenCaptureKit` stream, without this app's
//! playback.

use std::{
	ptr::{self, NonNull},
	slice,
	sync::{
		LazyLock,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::{
	AnyThread, DefinedClass, define_class, msg_send,
	rc::Retained,
	runtime::{NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_core_audio_types::AudioBuffer;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
	CGMainDisplayID, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess,
};
use objc2_core_media::{
	CMBlockBuffer, CMSampleBuffer, CMTime, kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSOperatingSystemVersion, NSProcessInfo};
use objc2_screen_capture_kit::{
	SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
	SCStreamErrorCode, SCStreamErrorDomain, SCStreamOutput, SCStreamOutputType, SCWindow,
};
use parking_lot::Mutex;
use stencil_i18n::tr;

use super::{AudioError, Captured, Deliver, SystemCapture, capture_stopped, start_failure};

const ANSWER: Duration = Duration::from_secs(10);
const AUDIO_RATE: u32 = SystemCapture::RATE;
const AUDIO_CHANNELS: u16 = SystemCapture::CHANNELS;

// Only ask for Screen Recording consent once in this process.
static ASKED: AtomicBool = AtomicBool::new(false);

/// An immutable snapshot or a translated error produced by a completion
/// handler.
struct Handoff(Result<Retained<SCShareableContent>, AudioError>);

// SAFETY: ScreenCaptureKit publishes this immutable snapshot to its completion
// queue. Only the receiving thread uses it after the handoff.
#[expect(clippy::non_send_fields_in_send_ty, reason = "see the safety comment")]
unsafe impl Send for Handoff {}

/// Whether this macOS supports sound capture with `ScreenCaptureKit`.
pub(super) fn available() -> bool {
	static AVAILABLE: LazyLock<bool> = LazyLock::new(|| {
		NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion {
			majorVersion: 13,
			minorVersion: 0,
			patchVersion: 0,
		})
	});
	*AVAILABLE
}

/// Captures the Mac's speaker audio, excluding this app's processes.
/// Dropping the returned capture stops the stream and drains its audio queue.
pub(super) fn open(deliver: Deliver) -> Result<AudioCapture, AudioError> {
	if !available() {
		return Err(AudioError::Unsupported(tr!("audio.mac_needs_13").into_owned()));
	}
	if !CGPreflightScreenCaptureAccess()
		&& (ASKED.swap(true, Ordering::Relaxed) || !CGRequestScreenCaptureAccess())
	{
		return Err(permission());
	}
	let filter = content_filter()?;
	let output = AudioOutput::new(deliver);
	let class =
		DispatchQueueAttr::with_qos_class(DispatchQueueAttr::SERIAL, DispatchQoS::UserInteractive, 0);
	let queue = DispatchQueue::new("so.stencil.platform.audio", Some(&class));
	// SAFETY: macOS 13 provides the audio setters. The output conforms to
	// both protocols, its ivars are thread-safe, and it outlives the stream.
	let stream = unsafe {
		let config = SCStreamConfiguration::new();
		config.setCapturesAudio(true);
		config.setSampleRate(AUDIO_RATE as isize);
		config.setChannelCount(AUDIO_CHANNELS as isize);
		config.setExcludesCurrentProcessAudio(true);
		// A display filter still takes a video configuration; no video is
		// delivered.
		config.setWidth(2);
		config.setHeight(2);
		config.setMinimumFrameInterval(CMTime::new(1, 1));
		config.setQueueDepth(3);
		let stream = SCStream::initWithFilter_configuration_delegate(
			SCStream::alloc(),
			&filter,
			&config,
			Some(ProtocolObject::from_ref(&*output)),
		);
		stream
			.addStreamOutput_type_sampleHandlerQueue_error(
				ProtocolObject::from_ref(&*output),
				SCStreamOutputType::Audio,
				Some(&queue),
			)
			.map_err(|error| start_error(&error))?;
		stream
	};
	let capture = AudioCapture { stream, output, queue };
	let (tx, rx) = flume::bounded(1);
	let handler = RcBlock::new(move |error: *mut NSError| {
		// SAFETY: the error is null or valid for this call.
		let result = unsafe { error.as_ref() }.map_or(Ok(()), |error| Err(start_error(error)));
		let _ = tx.try_send(result);
	});
	// SAFETY: the handler matches the completion signature and the stream copies
	// it.
	unsafe {
		capture
			.stream
			.startCaptureWithCompletionHandler(Some(&handler));
	};
	rx.recv_timeout(ANSWER)
		.map_err(|error| start_failure(&error))??;
	Ok(capture)
}

/// Selects the main display but excludes applications with our bundle ID, not
/// just the process creating the stream: a different process can play the
/// sound.
fn content_filter() -> Result<Retained<SCContentFilter>, AudioError> {
	// Connect to the window server before asking for shareable content.
	let main_display = CGMainDisplayID();
	let (tx, rx) = flume::bounded(1);
	let handler = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
		// SAFETY: both objects are valid for this call, or null. Retain the
		// snapshot to hand it to the waiting caller.
		let result = unsafe { Retained::retain(content) }.ok_or_else(|| {
			// SAFETY: the completion block's error pointer is valid or null.
			unsafe { error.as_ref() }
				.map_or_else(|| start_failure("ScreenCaptureKit returned no content"), start_error)
		});
		let _ = tx.try_send(Handoff(result));
	});
	// SAFETY: the handler matches the completion signature and ScreenCaptureKit
	// copies it.
	unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
	let Handoff(content) = rx
		.recv_timeout(ANSWER)
		.map_err(|error| start_failure(&error))?;
	let content = content?;
	// SAFETY: these are plain getters on the shareable content snapshot.
	let display = unsafe {
		content
			.displays()
			.iter()
			.find(|display| display.displayID() == main_display)
	}
	.ok_or_else(|| start_failure(&tr!("audio.no_device")))?;
	let excluded = if let Some(bundle) = NSBundle::mainBundle().bundleIdentifier() {
		// SAFETY: these are plain getters on the shareable content snapshot.
		let apps: Vec<_> = unsafe {
			content
				.applications()
				.iter()
				.filter(|app| app.bundleIdentifier() == bundle)
				.collect()
		};
		NSArray::from_retained_slice(&apps)
	} else {
		NSArray::new()
	};
	// SAFETY: the display and excluded apps came from the same content snapshot.
	Ok(unsafe {
		SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
			SCContentFilter::alloc(),
			&display,
			&excluded,
			&NSArray::<SCWindow>::new(),
		)
	})
}

fn permission() -> AudioError {
	AudioError::Permission(tr!("audio.mac_permission").into_owned())
}

fn start_error(error: &NSError) -> AudioError {
	// SAFETY: an immutable ScreenCaptureKit constant.
	let ours = &*error.domain() == unsafe { SCStreamErrorDomain };
	if (ours && SCStreamErrorCode(error.code()) == SCStreamErrorCode::UserDeclined)
		|| !CGPreflightScreenCaptureAccess()
	{
		permission()
	} else {
		start_failure(&error.localizedDescription())
	}
}

/// Keeps the stream, its weak delegate and the sample queue alive together.
pub(super) struct AudioCapture {
	stream: Retained<SCStream>,
	output: Retained<AudioOutput>,
	queue:  DispatchRetained<DispatchQueue>,
}

// SAFETY: SCStream can start and stop on any thread, DispatchQueue is
// thread-safe, and AudioOutput is only accessed through its Send + Sync ivars.
#[expect(clippy::non_send_fields_in_send_ty, reason = "see the safety comment")]
unsafe impl Send for AudioCapture {}

impl Drop for AudioCapture {
	fn drop(&mut self) {
		let deliver = self.output.ivars().deliver.lock().take();
		drop(deliver);
		let (tx, rx) = flume::bounded(1);
		let handler = RcBlock::new(move |_: *mut NSError| {
			let _ = tx.try_send(());
		});
		// SAFETY: the stream copies the matching completion handler. If it
		// has already stopped, the handler still completes with an error.
		unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&handler)) };
		if rx.recv_timeout(ANSWER).is_err() {
			tracing::warn!("the audio capture did not confirm it stopped");
		}
		// SAFETY: this output was registered for audio on this stream.
		let _ = unsafe {
			self.stream.removeStreamOutput_type_error(
				ProtocolObject::from_ref(&*self.output),
				SCStreamOutputType::Audio,
			)
		};
		// Finish any callbacks already submitted to the serial queue.
		self.queue.exec_sync(|| {});
	}
}

struct OutputIvars {
	deliver: Mutex<Option<Deliver>>,
	stereo:  Mutex<Vec<f32>>,
}

define_class!(
	// SAFETY: NSObject has no subclassing requirements. AudioOutput has no
	// custom Drop and its ivars are Send + Sync for the stream's queues.
	#[unsafe(super(NSObject))]
	#[ivars = OutputIvars]
	struct AudioOutput;

	// SAFETY: NSObjectProtocol has no safety requirements.
	unsafe impl NSObjectProtocol for AudioOutput {}

	// SAFETY: the method signature matches SCStreamOutput.
	unsafe impl SCStreamOutput for AudioOutput {
		#[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
		fn did_output(&self, _stream: &SCStream, buffer: &CMSampleBuffer, kind: SCStreamOutputType) {
			if kind == SCStreamOutputType::Audio {
				self.deliver(buffer);
			}
		}
	}

	// SAFETY: the method signature matches SCStreamDelegate.
	unsafe impl SCStreamDelegate for AudioOutput {
		#[unsafe(method(stream:didStopWithError:))]
		fn did_stop(&self, _stream: &SCStream, error: &NSError) {
			let mut callback = self.ivars().deliver.lock();
			if let Some(mut deliver) = callback.take() {
				deliver(Captured::Failed(capture_stopped(&error.localizedDescription())));
				drop(callback);
			}
		}
	}
);

impl AudioOutput {
	fn new(deliver: Deliver) -> Retained<Self> {
		let this = Self::alloc().set_ivars(OutputIvars {
			deliver: Mutex::new(Some(deliver)),
			stereo:  Mutex::new(Vec::new()),
		});
		// SAFETY: NSObject's designated initializer.
		unsafe { msg_send![super(this), init] }
	}

	/// Passes through interleaved stereo, or interleaves planar stereo and
	/// duplicates mono.
	fn deliver(&self, sample: &CMSampleBuffer) {
		// SAFETY: the callback supplies a valid audio CMSampleBuffer.
		let Ok(frames) = usize::try_from(unsafe { sample.num_samples() }) else {
			return;
		};
		if frames == 0 {
			return;
		}
		let Some(audio) = AudioBuffers::read(sample) else {
			return;
		};
		let ivars = self.ivars();
		let Some(len) = frames.checked_mul(usize::from(AUDIO_CHANNELS)) else {
			return;
		};
		let (left, right) = match audio.list.count {
			1 => {
				if let Some(stereo) = audio.samples(0, u32::from(AUDIO_CHANNELS), len) {
					self.push(stereo);
					return;
				}
				let Some(mono) = audio.samples(0, 1, frames) else {
					return;
				};
				(mono, mono)
			},
			2 => {
				let (Some(left), Some(right)) =
					(audio.samples(0, 1, frames), audio.samples(1, 1, frames))
				else {
					return;
				};
				(left, right)
			},
			_ => return,
		};
		let mut stereo = ivars.stereo.lock();
		stereo.clear();
		stereo.reserve(len);
		stereo.extend(left.iter().zip(right).flat_map(|(&l, &r)| [l, r]));
		self.push(&stereo);
	}

	fn push(&self, samples: &[f32]) {
		if let Some(deliver) = self.ivars().deliver.lock().as_mut() {
			deliver(Captured::Samples(samples));
		}
	}
}

/// C's variable-sized `AudioBufferList` with storage for two mono planes.
#[repr(C)]
struct StereoBufferList {
	count:   u32,
	buffers: [AudioBuffer; 2],
}

/// An audio buffer list and the retained block owning the data it points to.
struct AudioBuffers {
	list:   StereoBufferList,
	_block: CFRetained<CMBlockBuffer>,
}

impl AudioBuffers {
	fn read(sample: &CMSampleBuffer) -> Option<Self> {
		let mut list = StereoBufferList {
			count:   0,
			buffers: [AudioBuffer {
				mNumberChannels: 0,
				mDataByteSize:   0,
				mData:           ptr::null_mut(),
			}; 2],
		};
		let mut block = ptr::null_mut();
		// SAFETY: list has the AudioBufferList layout and storage for the
		// passed byte size; block is a writable out-pointer.
		let status = unsafe {
			sample.audio_buffer_list_with_retained_block_buffer(
				ptr::null_mut(),
				ptr::from_mut(&mut list).cast(),
				size_of::<StereoBufferList>(),
				None,
				None,
				kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
				&mut block,
			)
		};
		if status != 0 {
			return None;
		}
		let block = NonNull::new(block)?;
		// SAFETY: on success the API gives us a retained block buffer.
		let block = unsafe { CFRetained::from_raw(block) };
		Some(Self { list, _block: block })
	}

	fn samples(&self, index: usize, channels: u32, len: usize) -> Option<&[f32]> {
		let buffer = &self.list.buffers[index];
		if buffer.mNumberChannels != channels
			|| buffer.mData.is_null()
			|| (buffer.mDataByteSize as usize) < len.checked_mul(size_of::<f32>())?
		{
			return None;
		}
		// SAFETY: ScreenCaptureKit supplies LPCM Float32. We requested aligned,
		// contiguous data, checked its length, and retain its block in self.
		Some(unsafe { slice::from_raw_parts(buffer.mData.cast(), len) })
	}
}
