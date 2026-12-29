//! Windows.Graphics.Capture of one chosen window or display. Never run by tests.

use super::super::rules::{self, Resize};
use super::super::{FrameView, Frames};
use super::d3d::{self, Readback};
use super::sources::{Dpi, hmonitor, hwnd};
use crate::signal::Signal;
use crate::{fail, os_error, pixels};
use aaacord_types::media::{CaptureKind, CaptureOptions, CaptureSource, MediaError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, mpsc};
use std::time::Duration;
use windows::Foundation::Metadata::ApiInformation;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
    GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
/// The longest a share waits for consent to drop the border.
const CONSENT_LIMIT: Duration = Duration::from_secs(1);

/// Drops the yellow border Windows draws around what is captured.
fn hide_border(session: &GraphicsCaptureSession) {
    let present = ApiInformation::IsPropertyPresent(
        &"Windows.Graphics.Capture.GraphicsCaptureSession".into(),
        &"IsBorderRequired".into(),
    )
    .unwrap_or(false);
    rules::hide_border(present, ask_borderless, || {
        session.SetIsBorderRequired(false)
    });
}

/// Microsoft requires asking before the border can go. Asked once a run, on the capture
/// thread. The answer isn't read: without access the setter is simply ignored.
fn ask_borderless() {
    static ASKED: Once = Once::new();
    ASKED.call_once(|| {
        let (done, answered) = mpsc::sync_channel(1);
        let asked =
            GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
                .and_then(|request| {
                    request.when(move |_| {
                        let _ = done.send(());
                    })
                });
        if asked.is_ok() {
            let _ = answered.recv_timeout(CONSENT_LIMIT);
        }
    });
}

pub(super) struct Graphics {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: (u32, u32),
    max_height: u32,
    readback: Readback,
    closed: Arc<AtomicBool>,
    tokens: (i64, i64),
}

fn refused(kind: CaptureKind, error: &windows::core::Error) -> MediaError {
    os_error(
        match kind {
            CaptureKind::Window => {
                "Windows couldn't capture this window. It may be closing or protected."
            }
            CaptureKind::Monitor => "Windows couldn't capture this display.",
        },
        error,
    )
}

impl Graphics {
    pub fn open(
        source: &CaptureSource,
        options: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Self, MediaError> {
        let _dpi = Dpi::physical();
        let refused = |e: windows::core::Error| refused(source.kind, &e);
        // SAFETY: the interop factory is called with a handle the engine just verified;
        // a stale one makes the call fail.
        let item: GraphicsCaptureItem = unsafe {
            let interop: IGraphicsCaptureItemInterop = windows::core::factory::<
                GraphicsCaptureItem,
                IGraphicsCaptureItemInterop,
            >()
            .map_err(|e| os_error("Windows Graphics Capture isn't available on this PC.", &e))?;
            match source.kind {
                CaptureKind::Window => interop.CreateForWindow(hwnd(source.handle)),
                CaptureKind::Monitor => interop.CreateForMonitor(hmonitor(source.handle)),
            }
        }
        .map_err(refused)?;
        let size = item.Size().map_err(refused)?;
        let content = (
            u32::try_from(size.Width).unwrap_or(0),
            u32::try_from(size.Height).unwrap_or(0),
        );
        if !rules::surface_ok(content.0, content.1) {
            return Err(fail(rules::BAD_SIZE));
        }
        let (device, context) = d3d::device()?;
        let dxgi: IDXGIDevice = device.cast().map_err(refused)?;
        // SAFETY: wraps a live DXGI device.
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|d| d.cast())
            .map_err(refused)?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, FORMAT, 2, size)
            .map_err(refused)?;
        let session = pool.CreateCaptureSession(&item).map_err(refused)?;
        // Older builds cannot turn the pointer off; that is better reported than ignored.
        session
            .SetIsCursorCaptureEnabled(options.cursor)
            .map_err(refused)?;
        let arrived = wake.clone();
        let frame_token = pool
            .FrameArrived(
                &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                    arrived.set();
                    Ok(())
                }),
            )
            .map_err(refused)?;
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let closed_token = item
            .Closed(
                &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                    flag.store(true, Ordering::Release);
                    wake.set();
                    Ok(())
                }),
            )
            .map_err(refused)?;
        let graphics = Self {
            device,
            context,
            winrt,
            item,
            pool,
            session,
            size: content,
            max_height: options.max_height,
            readback: Readback::default(),
            closed,
            tokens: (frame_token, closed_token),
        };
        hide_border(&graphics.session);
        graphics.session.StartCapture().map_err(refused)?;
        Ok(graphics)
    }

    /// The newest frame, so a still source is never left one behind.
    fn latest(&self) -> Option<Direct3D11CaptureFrame> {
        let mut latest = None;
        for _ in 0..4 {
            let Ok(frame) = self.pool.TryGetNextFrame() else {
                break;
            };
            if let Some(older) = latest.replace(frame) {
                let _ = older.Close();
            }
        }
        latest
    }

    fn copy(
        &mut self,
        frame: &Direct3D11CaptureFrame,
        take: &mut dyn FnMut(FrameView<'_>),
    ) -> windows::core::Result<Result<bool, MediaError>> {
        let content = frame.ContentSize()?;
        match rules::resize(self.size, (content.Width, content.Height)) {
            Resize::Keep => {}
            Resize::Unsupported => return Ok(Err(fail(rules::BAD_SIZE))),
            Resize::Recreate => {
                self.size = (content.Width as u32, content.Height as u32);
                frame.Close()?;
                self.pool.Recreate(
                    &self.winrt,
                    FORMAT,
                    2,
                    SizeInt32 {
                        Width: content.Width,
                        Height: content.Height,
                    },
                )?;
                return Ok(Ok(false));
            }
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the surface of a capture frame is a D3D11 texture.
        let surface: ID3D11Texture2D = unsafe { access.GetInterface() }?;
        let Some(target) = pixels::share_size(self.size.0, self.size.1, self.max_height) else {
            return Ok(Err(fail(rules::BAD_SIZE)));
        };
        Ok(self
            .readback
            .read(
                &self.device,
                &self.context,
                &surface,
                self.size,
                target,
                take,
            )
            .map(|()| true))
    }
}

impl Frames for Graphics {
    fn newest(&mut self, take: &mut dyn FnMut(FrameView<'_>)) -> Result<bool, MediaError> {
        let Some(frame) = self.latest() else {
            return Ok(false);
        };
        let result = self.copy(&frame, take);
        let _ = frame.Close();
        result.map_err(|e| os_error("Screen capture stopped.", &e))?
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.tokens.0);
        let _ = self.item.RemoveClosed(self.tokens.1);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
