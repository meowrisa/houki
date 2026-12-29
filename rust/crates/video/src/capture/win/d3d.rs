//! Getting a GPU surface into memory, shrunk by halves on the GPU first when the share is
//! much smaller than the source. Tested on synthetic textures.

use super::super::FrameView;
use crate::{fail, os_error};
use aaacord_types::media::MediaError;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11ShaderResourceView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

fn failed(error: windows::core::Error) -> MediaError {
    os_error("The graphics device failed.", &error)
}

fn device_of(kind: D3D_DRIVER_TYPE) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    // SAFETY: standard device creation with out-parameters.
    unsafe {
        D3D11CreateDevice(
            None,
            kind,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    device.zip(context).ok_or_else(windows::core::Error::empty)
}

/// Hardware with BGRA support; WARP for remote desktops.
pub(crate) fn device() -> Result<(ID3D11Device, ID3D11DeviceContext), MediaError> {
    device_of(D3D_DRIVER_TYPE_HARDWARE)
        .or_else(|_| device_of(D3D_DRIVER_TYPE_WARP))
        .map_err(failed)
}

/// How many times both sides can be halved while staying at least as large as `target`.
pub(crate) fn halvings(source: (u32, u32), target: (u32, u32)) -> u32 {
    let mut level = 0;
    while level < 4
        && (source.0 >> (level + 1)) >= target.0.max(1)
        && (source.1 >> (level + 1)) >= target.1.max(1)
    {
        level += 1;
    }
    level
}

struct Sized<T> {
    size: (u32, u32),
    value: T,
}

/// Reuses its textures from frame to frame and remakes them when a size changes.
#[derive(Default)]
pub(crate) struct Readback {
    staging: Option<Sized<ID3D11Texture2D>>,
    mips: Option<Sized<(u32, ID3D11Texture2D, ID3D11ShaderResourceView)>>,
}

fn texture(
    device: &ID3D11Device,
    description: &D3D11_TEXTURE2D_DESC,
) -> Result<ID3D11Texture2D, MediaError> {
    let mut made = None;
    // SAFETY: a plain description and no initial data.
    unsafe { device.CreateTexture2D(description, None, Some(&mut made)) }.map_err(failed)?;
    made.ok_or_else(|| fail("The graphics device failed."))
}

fn describe(size: (u32, u32), levels: u32, staging: bool) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        MipLevels: levels,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: if staging {
            D3D11_USAGE_STAGING
        } else {
            D3D11_USAGE_DEFAULT
        },
        BindFlags: if staging {
            0
        } else {
            (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32
        },
        CPUAccessFlags: if staging {
            D3D11_CPU_ACCESS_READ.0 as u32
        } else {
            0
        },
        MiscFlags: if staging {
            0
        } else {
            D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32
        },
    }
}

impl Readback {
    /// Maps the top-left `content` of a BGRA texture, at least as large as `target` and
    /// halved on the GPU where that helps.
    #[allow(clippy::too_many_arguments)]
    pub fn read(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        content: (u32, u32),
        target: (u32, u32),
        take: &mut dyn FnMut(FrameView<'_>),
    ) -> Result<(), MediaError> {
        let mut available = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: fills the description.
        unsafe { source.GetDesc(&mut available) };
        if content.0 == 0
            || content.1 == 0
            || content.0 > available.Width
            || content.1 > available.Height
            || available.Format != DXGI_FORMAT_B8G8R8A8_UNORM
        {
            return Err(fail("Unsupported capture surface."));
        }
        let level = halvings(content, target);
        let size = ((content.0 >> level).max(1), (content.1 >> level).max(1));
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: content.0,
            bottom: content.1,
            back: 1,
        };
        if !self.staging.as_ref().is_some_and(|s| s.size == size) {
            self.staging = Some(Sized {
                size,
                value: texture(device, &describe(size, 1, true))?,
            });
        }
        let Some(staging) = self.staging.as_ref().map(|s| &s.value) else {
            return Err(fail("The graphics device failed."));
        };
        // SAFETY: both textures belong to this device, the box lies inside the source and
        // each destination is exactly the size of what is copied into it.
        unsafe {
            if level == 0 {
                context.CopySubresourceRegion(staging, 0, 0, 0, 0, source, 0, Some(&region));
            } else {
                if !self
                    .mips
                    .as_ref()
                    .is_some_and(|m| m.size == content && m.value.0 == level)
                {
                    let chain = texture(device, &describe(content, level + 1, false))?;
                    let mut view = None;
                    device
                        .CreateShaderResourceView(&chain, None, Some(&mut view))
                        .map_err(failed)?;
                    let view = view.ok_or_else(|| fail("The graphics device failed."))?;
                    self.mips = Some(Sized {
                        size: content,
                        value: (level, chain, view),
                    });
                }
                let Some((_, chain, view)) = self.mips.as_ref().map(|m| &m.value) else {
                    return Err(fail("The graphics device failed."));
                };
                context.CopySubresourceRegion(chain, 0, 0, 0, 0, source, 0, Some(&region));
                context.GenerateMips(view);
                context.CopySubresourceRegion(staging, 0, 0, 0, 0, chain, level, None);
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(failed)?;
            let stride = mapped.RowPitch as usize;
            let row = size.0 as usize * 4;
            if !mapped.pData.is_null() && stride >= row {
                // The last row is not necessarily padded.
                let length = stride * (size.1 as usize - 1) + row;
                take(FrameView {
                    data: std::slice::from_raw_parts(mapped.pData.cast(), length),
                    stride,
                    width: size.0,
                    height: size.1,
                    source: content,
                });
                context.Unmap(staging, 0);
                Ok(())
            } else {
                context.Unmap(staging, 0);
                Err(fail("The graphics device failed."))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::Apartment;
    use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;

    /// Uploads a drawn BGRA picture as a texture.
    fn upload(device: &ID3D11Device, size: (u32, u32), pixels: &[u8]) -> ID3D11Texture2D {
        let mut description = describe(size, 1, false);
        description.MiscFlags = 0;
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: size.0 * 4,
            SysMemSlicePitch: 0,
        };
        let mut made = None;
        // SAFETY: `pixels` holds every row the description names.
        unsafe { device.CreateTexture2D(&description, Some(&data), Some(&mut made)) }.unwrap();
        made.unwrap()
    }

    #[test]
    fn halving_never_goes_below_the_target() {
        assert_eq!(halvings((3840, 2160), (1280, 720)), 1);
        assert_eq!(halvings((3840, 2160), (1920, 1080)), 1);
        assert_eq!(halvings((2560, 1440), (1920, 1080)), 0);
        assert_eq!(halvings((3840, 2160), (640, 360)), 2);
        assert_eq!(halvings((8000, 4000), (34, 34)), 4);
        assert_eq!(halvings((1, 1), (34, 34)), 0);
    }

    #[test]
    fn synthetic_textures_are_read_back_whole_cropped_and_halved() {
        let _apartment = Apartment::com().unwrap();
        for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let (device, context) = match device_of(kind) {
                Ok(made) => made,
                // A machine without a GPU still has WARP, which must work.
                Err(_) if kind == D3D_DRIVER_TYPE_HARDWARE => {
                    eprintln!("NOTE: no hardware D3D11 device");
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            // Left half blue, right half red, on a 642 x 362 texture.
            let (w, h) = (642u32, 362u32);
            let pixels: Vec<u8> = (0..w * h)
                .flat_map(|i| {
                    if i % w < 320 {
                        [200, 0, 0, 255]
                    } else {
                        [0, 0, 200, 255]
                    }
                })
                .collect();
            let source = upload(&device, (w, h), &pixels);
            let mut readback = Readback::default();
            for (content, target, expected) in [
                ((642, 362), (642, 362), (642, 362)),
                ((640, 360), (640, 360), (640, 360)),
                ((640, 360), (320, 180), (320, 180)),
                ((640, 360), (100, 50), (160, 90)),
                ((640, 360), (640, 360), (640, 360)),
            ] {
                let mut seen = false;
                readback
                    .read(&device, &context, &source, content, target, &mut |view| {
                        assert_eq!((view.width, view.height), expected);
                        assert_eq!(view.source, content);
                        for y in [0, view.height - 1] {
                            let row = &view.data[y as usize * view.stride..];
                            assert_eq!(&row[..4], [200, 0, 0, 255]);
                            let right = (view.width as usize - 1) * 4;
                            assert_eq!(&row[right..right + 4], [0, 0, 200, 255]);
                        }
                        seen = true;
                    })
                    .unwrap();
                assert!(seen);
            }
            assert!(
                readback
                    .read(&device, &context, &source, (700, 10), (10, 10), &mut |_| {})
                    .is_err()
            );
        }
    }
}
