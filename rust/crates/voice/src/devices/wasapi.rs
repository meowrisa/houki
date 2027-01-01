//! Shared-mode, event-driven WASAPI. Windows converts between the endpoint's format
//! and ours (48 kHz; mono capture, stereo render).
//!
//! Each stream owns one thread that does all of its COM work. Dropping the stream
//! signals that thread and joins it. Only endpoint enumeration is covered by tests.

use super::{
    AudioDevices, AudioStream, CaptureSink, DeviceError, Direction, Endpoint, Lost, RenderSource,
    listing,
};
use aaacord_types::diag;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice,
    IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture,
    eMultimedia, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR};

const CAPTURE_BUFFER_MS: i64 = 30;
const RENDER_BUFFER_MS: i64 = 40;

/// The system's audio endpoints.
#[derive(Clone, Copy, Debug, Default)]
pub struct Wasapi;

/// Balances `CoInitializeEx` on the current thread.
struct Apartment(bool);

impl Apartment {
    fn enter() -> Self {
        // SAFETY: balanced by `CoUninitialize` only when initialisation succeeded. A
        // thread already in another apartment keeps it and COM still works.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches the successful initialisation above.
            unsafe { CoUninitialize() }
        }
    }
}

/// An auto-reset event.
struct Event(HANDLE);

// SAFETY: event handles may be signalled and waited on from any thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: an unnamed auto-reset event with default security.
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map(Self)
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    // SAFETY: COM is initialised on this thread.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// Copies and frees a COM-allocated string.
fn take_string(value: PWSTR) -> String {
    if value.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated string that the callee allocated for us.
    unsafe {
        let text = value.to_string().unwrap_or_default();
        CoTaskMemFree(Some(value.0.cast_const().cast()));
        text
    }
}

fn describe(device: &IMMDevice) -> windows::core::Result<Endpoint> {
    // SAFETY: straightforward property reads on a live device.
    unsafe {
        let id = take_string(device.GetId()?);
        let store = device.OpenPropertyStore(STGM_READ)?;
        let name = store.GetValue(&PKEY_Device_FriendlyName)?;
        Ok(Endpoint {
            id,
            label: name.to_string(),
        })
    }
}

fn active(direction: Direction) -> windows::core::Result<Vec<Endpoint>> {
    let _com = Apartment::enter();
    let flow = match direction {
        Direction::Input => eCapture,
        Direction::Output => eRender,
    };
    // SAFETY: enumeration only; no stream is created.
    unsafe {
        let devices = enumerator()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        let mut result = Vec::new();
        for index in 0..devices.GetCount()? {
            if let Ok(endpoint) = devices.Item(index).and_then(|d| describe(&d)) {
                result.push(endpoint);
            }
        }
        Ok(result)
    }
}

/// Resolves an endpoint, insisting it is active and points the right way.
fn open(id: &str, direction: Direction) -> Result<IMMDevice, DeviceError> {
    let flow = match direction {
        Direction::Input => eCapture,
        Direction::Output => eRender,
    };
    let find = || -> windows::core::Result<Option<IMMDevice>> {
        // SAFETY: lookups on the enumerator.
        unsafe {
            let enumerator = enumerator()?;
            let device = if id.is_empty() {
                enumerator.GetDefaultAudioEndpoint(flow, eMultimedia)?
            } else {
                enumerator.GetDevice(&HSTRING::from(id))?
            };
            let endpoint: IMMEndpoint = device.cast()?;
            let usable =
                device.GetState()? == DEVICE_STATE_ACTIVE && endpoint.GetDataFlow()? == flow;
            Ok(usable.then_some(device))
        }
    };
    find().ok().flatten().ok_or(DeviceError::Unavailable {
        input: direction == Direction::Input,
        default: id.is_empty(),
    })
}

fn client(
    device: &IMMDevice,
    channels: u16,
    buffer_ms: i64,
    ready: &Event,
) -> windows::core::Result<IAudioClient> {
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: channels,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 48_000 * u32::from(channels) * 2,
        nBlockAlign: channels * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    // SAFETY: the format outlives the call; the event outlives the client.
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            buffer_ms * 10_000,
            0,
            &format,
            None,
        )?;
        client.SetEventHandle(ready.0)?;
        Ok(client)
    }
}

/// Waits for the next buffer. `false` asks the thread to exit.
fn next(ready: &Event, stop: &AtomicBool) -> windows::core::Result<bool> {
    // SAFETY: a live event handle. The timeout bounds a silent endpoint.
    let waited = unsafe { WaitForSingleObject(ready.0, 2_000) };
    if stop.load(Ordering::Acquire) {
        return Ok(false);
    }
    if waited == WAIT_OBJECT_0 || waited == WAIT_TIMEOUT {
        Ok(true)
    } else {
        Err(windows::core::Error::from_thread())
    }
}

fn capture_loop(
    client: &IAudioClient,
    ready: &Event,
    stop: &AtomicBool,
    sink: &mut CaptureSink,
) -> windows::core::Result<()> {
    // SAFETY: the service belongs to this initialised capture client.
    let capture: IAudioCaptureClient = unsafe { client.GetService()? };
    let silence = [0i16; 480];
    while next(ready, stop)? {
        loop {
            // SAFETY: GetBuffer/ReleaseBuffer are paired, and the slice is used only
            // between them. A mono 16-bit packet holds `frames` samples.
            unsafe {
                if capture.GetNextPacketSize()? == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags) = (0u32, 0u32);
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let mut left = frames as usize;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    while left > 0 {
                        let count = left.min(silence.len());
                        sink(&silence[..count]);
                        left -= count;
                    }
                } else {
                    sink(std::slice::from_raw_parts(data.cast::<i16>(), left));
                }
                capture.ReleaseBuffer(frames)?;
            }
        }
    }
    Ok(())
}

fn render_loop(
    client: &IAudioClient,
    render: &IAudioRenderClient,
    ready: &Event,
    stop: &AtomicBool,
    source: &mut RenderSource,
) -> windows::core::Result<()> {
    // SAFETY: a query on the initialised client.
    let size = unsafe { client.GetBufferSize()? };
    while next(ready, stop)? {
        fill(client, render, size, source)?;
    }
    Ok(())
}

fn fill(
    client: &IAudioClient,
    render: &IAudioRenderClient,
    size: u32,
    source: &mut RenderSource,
) -> windows::core::Result<()> {
    // SAFETY: the buffer holds `frames` stereo frames until it is released.
    unsafe {
        let frames = size.saturating_sub(client.GetCurrentPadding()?);
        if frames == 0 {
            return Ok(());
        }
        let data = render.GetBuffer(frames)?;
        source(std::slice::from_raw_parts_mut(
            data.cast::<i16>(),
            frames as usize * 2,
        ));
        render.ReleaseBuffer(frames, 0)
    }
}

struct Stream {
    stop: Arc<AtomicBool>,
    ready: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl AudioStream for Stream {}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // SAFETY: a live event handle; this only wakes the worker.
        let _ = unsafe { SetEvent(self.ready.0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

enum Work {
    Capture(CaptureSink),
    Render(RenderSource),
}

/// Starts the worker and reports whether the device opened.
fn start(id: &str, mut work: Work, lost: Lost) -> Result<Box<dyn AudioStream>, DeviceError> {
    let stop = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(Event::new().map_err(|e| DeviceError::Backend(e.message()))?);
    let (opened, result) = mpsc::sync_channel::<Result<(), DeviceError>>(1);
    let (id, stopping, event) = (id.to_owned(), stop.clone(), ready.clone());
    let thread = std::thread::Builder::new()
        .name("aaacord-audio".into())
        .spawn(move || {
            let _com = Apartment::enter();
            let direction = match work {
                Work::Capture(_) => Direction::Input,
                Work::Render(_) => Direction::Output,
            };
            let mut prepare =
                || -> Result<(IAudioClient, Option<IAudioRenderClient>), DeviceError> {
                    let device = open(&id, direction)?;
                    let failed = |e: windows::core::Error| DeviceError::Backend(e.message());
                    match &mut work {
                        Work::Capture(_) => {
                            let client =
                                client(&device, 1, CAPTURE_BUFFER_MS, &event).map_err(failed)?;
                            // SAFETY: an initialised client.
                            unsafe { client.Start() }.map_err(failed)?;
                            Ok((client, None))
                        }
                        Work::Render(source) => {
                            let client =
                                client(&device, 2, RENDER_BUFFER_MS, &event).map_err(failed)?;
                            // SAFETY: the render service of an initialised render client.
                            let render: IAudioRenderClient =
                                unsafe { client.GetService() }.map_err(failed)?;
                            // SAFETY: a query on the initialised client.
                            let size = unsafe { client.GetBufferSize() }.map_err(failed)?;
                            fill(&client, &render, size, source).map_err(failed)?;
                            // SAFETY: an initialised, primed client.
                            unsafe { client.Start() }.map_err(failed)?;
                            Ok((client, Some(render)))
                        }
                    }
                };
            let (client, render) = match prepare() {
                Ok(parts) => parts,
                Err(error) => {
                    let _ = opened.send(Err(error));
                    return;
                }
            };
            if opened.send(Ok(())).is_err() {
                return;
            }
            let ran = match (&mut work, &render) {
                (Work::Capture(sink), _) => capture_loop(&client, &event, &stopping, sink),
                (Work::Render(source), Some(render)) => {
                    render_loop(&client, render, &event, &stopping, source)
                }
                (Work::Render(_), None) => Ok(()),
            };
            // SAFETY: stopping a started client.
            let _ = unsafe { client.Stop() };
            if let Err(error) = ran
                && !stopping.load(Ordering::Acquire)
            {
                diag::record(diag::Event::AudioLost {
                    input: direction == Direction::Input,
                    os_error: Some(error.code().0),
                });
                lost();
            }
        })
        .map_err(|e| DeviceError::Backend(e.to_string()))?;
    let stream = Stream {
        stop,
        ready,
        thread: Some(thread),
    };
    result
        .recv()
        .map_err(|_| DeviceError::Backend("audio worker stopped".into()))??;
    Ok(Box::new(stream))
}

impl AudioDevices for Wasapi {
    fn endpoints(&self, direction: Direction, current: &str) -> Vec<Endpoint> {
        listing(active(direction).unwrap_or_default(), current)
    }

    fn capture(
        &self,
        id: &str,
        sink: CaptureSink,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        start(id, Work::Capture(sink), lost)
    }

    fn play(
        &self,
        id: &str,
        source: RenderSource,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        start(id, Work::Render(source), lost)
    }
}
