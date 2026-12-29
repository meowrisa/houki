//! System sound through process loopback, excluding this process tree, so call
//! participants are never sent their own voices. There is no
//! fallback to an unrestricted loopback. Tests only look at the activation parameters.

use super::super::Samples;
use crate::signal::Signal;
use crate::{fail, os_error};
use aaacord_types::media::MediaError;
use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVE_FORMAT_PCM, WAVEFORMATEX,
};
use windows::Win32::System::Com::BLOB;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{Interface, Ref};
use windows_core::implement;

const UNAVAILABLE: &str = "Stream sound is unavailable on this PC.";
const OPEN_LIMIT: Duration = Duration::from_secs(5);
/// A packet is normally 10 ms; one second is already nonsense.
const MAX_FRAMES: u32 = 48_000;

fn activation(process: u32) -> AUDIOCLIENT_ACTIVATION_PARAMS {
    AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completed(Arc<Signal>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Completed_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        self.0.set();
        Ok(())
    }
}

fn failed(error: windows::core::Error) -> MediaError {
    os_error(UNAVAILABLE, &error)
}

fn activate() -> Result<IAudioClient, MediaError> {
    let done = Arc::new(Signal::new().ok_or_else(|| fail(UNAVAILABLE))?);
    let handler: IActivateAudioInterfaceCompletionHandler = Completed(done.clone()).into();
    let mut parameters = activation(std::process::id());
    // A VT_BLOB pointing at a local. It must not be cleared, which would free the local.
    let blob = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&raw mut parameters).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    });
    // SAFETY: the parameters are read during the call; the handler is reference counted
    // by the system, so a late completion after a timeout stays valid.
    unsafe {
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*blob),
            &handler,
        )
        .map_err(failed)?;
        if !done.wait(Some(OPEN_LIMIT)) {
            return Err(fail(UNAVAILABLE));
        }
        let mut status = windows::core::HRESULT(0);
        let mut activated = None;
        operation
            .GetActivateResult(&mut status, &mut activated)
            .map_err(failed)?;
        status.ok().map_err(failed)?;
        activated
            .ok_or_else(|| fail(UNAVAILABLE))?
            .cast()
            .map_err(failed)
    }
}

pub(super) struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    samples: Vec<i16>,
    // The client signals it until Drop has stopped the stream.
    _wake: Arc<Signal>,
}

impl Loopback {
    pub fn open(wake: Arc<Signal>) -> Result<Self, MediaError> {
        let client = activate()?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 192_000,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // SAFETY: the format outlives Initialize; the event outlives the started stream.
        unsafe {
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK
                        | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                    2_000_000,
                    0,
                    &format,
                    None,
                )
                .map_err(failed)?;
            client.SetEventHandle(wake.handle()).map_err(failed)?;
            let capture: IAudioCaptureClient = client.GetService().map_err(failed)?;
            client.Start().map_err(failed)?;
            Ok(Self {
                client,
                capture,
                samples: Vec::new(),
                _wake: wake,
            })
        }
    }
}

impl Samples for Loopback {
    fn read(&mut self, take: &mut dyn FnMut(&[i16])) -> Result<(), MediaError> {
        let failed = |e: windows::core::Error| os_error("Stream sound stopped.", &e);
        // Bounded, so a source that never runs dry cannot hold the thread here.
        for _ in 0..200 {
            // SAFETY: each buffer is read only between GetBuffer and ReleaseBuffer.
            unsafe {
                if self.capture.GetNextPacketSize().map_err(failed)? == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags) = (0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(failed)?;
                let count = frames.min(MAX_FRAMES) as usize * 2;
                self.samples.clear();
                self.samples.resize(count, 0);
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 && !data.is_null() {
                    std::ptr::copy_nonoverlapping(
                        data,
                        self.samples.as_mut_ptr().cast::<u8>(),
                        count * 2,
                    );
                }
                self.capture.ReleaseBuffer(frames).map_err(failed)?;
                take(&self.samples);
            }
        }
        Ok(())
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        // SAFETY: stopping a started client.
        let _ = unsafe { self.client.Stop() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_always_excludes_our_own_process_tree() {
        let parameters = activation(1234);
        assert_eq!(
            parameters.ActivationType,
            AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK
        );
        // SAFETY: the union was built with this member.
        let loopback = unsafe { parameters.Anonymous.ProcessLoopbackParams };
        assert_eq!(loopback.TargetProcessId, 1234);
        assert_eq!(
            loopback.ProcessLoopbackMode,
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
        );
    }
}
