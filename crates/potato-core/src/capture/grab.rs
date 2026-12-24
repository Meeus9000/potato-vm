//! Takes pictures of a window with Windows Graphics Capture. This also works
//! while other windows cover it.

use std::{path::Path, sync::Once, thread, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use windows::{
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{GENERIC_WRITE, HMODULE, HWND, POINT, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Dxgi::{
                Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                IDXGIDevice,
            },
            Gdi::ClientToScreen,
            Imaging::{
                CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat24bppBGR,
                IWICImagingFactory, WICBitmapEncoderNoCache,
            },
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoIncrementMTAUsage},
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
                RO_INIT_MULTITHREADED, RoInitialize,
            },
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::{GetClientRect, IsIconic},
        },
    },
    core::{HSTRING, Interface, factory},
};

use crate::window::Window;

/// How many times to look for the first picture, and how long to wait between.
const TRIES: u32 = 100;
const PAUSE: Duration = Duration::from_millis(20);

/// Prepares a thread for the calls in this module. Sizes are real pixels then,
/// also when Windows makes everything larger.
pub fn prepare_thread() -> Result<()> {
    // Windows removes its own code when the last such thread ends. Its picture
    // threads can still run then, which crashes the program. So this keeps the
    // code until the program ends.
    static KEEP: Once = Once::new();
    // SAFETY: the call has no requirements, and is never taken back.
    KEEP.call_once(|| unsafe {
        let _ = CoIncrementMTAUsage();
    });
    // SAFETY: both calls only change this thread, which is ours.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }
    Ok(())
}

pub fn on_own_thread<T: Send>(work: impl FnOnce() -> Result<T> + Send) -> Result<T> {
    thread::scope(|scope| {
        scope
            .spawn(|| prepare_thread().and_then(|()| work()))
            .join()
            .unwrap_or_else(|_| bail!("the screenshot stopped by accident"))
    })
}

/// A picture on the graphics card.
#[derive(Clone)]
pub struct Texture {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
}

pub struct Grabber {
    window: HWND,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// The size of the whole window in the pool.
    size: SizeInt32,
    /// The last picture, without the frame of the window.
    last: Option<Texture>,
}

impl Grabber {
    pub fn new(window: &Window, cursor: bool) -> Result<Self> {
        let window = HWND(window.handle());
        // SAFETY: the calls accept any window handle, and the results are only
        // used when the calls succeed.
        unsafe {
            ensure!(
                !IsIconic(window).as_bool(),
                "the macOS window is minimized; open it first"
            );
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("cannot use the graphics card")?;
            let device: ID3D11Device = device.context("no graphics card")?;
            let context = context.context("no graphics card")?;
            let winrt: IDirect3DDevice =
                CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()?;
            let item: GraphicsCaptureItem =
                factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?
                    .CreateForWindow(window)
                    .context("Windows does not let the app see the macOS window")?;
            let size = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            // Windows 10 cannot hide its yellow border. It is not in the picture.
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetIsCursorCaptureEnabled(cursor);
            session.StartCapture()?;
            Ok(Self {
                window,
                device,
                context,
                winrt,
                pool,
                session,
                size,
                last: None,
            })
        }
    }

    /// The newest picture, if the window changed since the last call.
    pub fn next(&mut self) -> Result<Option<Texture>> {
        let mut newest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            newest = Some(frame);
        }
        let Some(frame) = newest else {
            return Ok(None);
        };
        let size = frame.ContentSize()?;
        if size != self.size {
            // The picture was cut to the old size, so wait for the next one.
            drop(frame);
            self.size = size;
            if size.Width > 0 && size.Height > 0 {
                self.pool.Recreate(
                    &self.winrt,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    size,
                )?;
            }
            return Ok(None);
        }
        // SAFETY: the texture belongs to the frame, which lives until the copy
        // is ordered.
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let whole: ID3D11Texture2D = access.GetInterface()?;
            let Some(area) = self.inside() else {
                return Ok(None);
            };
            let (width, height) = (area.right - area.left, area.bottom - area.top);
            let last = match self.last.take() {
                Some(last) if (last.width, last.height) == (width, height) => last,
                _ => self.texture(width, height)?,
            };
            self.context
                .CopySubresourceRegion(&last.texture, 0, 0, 0, 0, &whole, 0, Some(&area));
            self.last = Some(last);
        }
        Ok(self.last.clone())
    }

    /// Where macOS is in the picture of the window, without title and borders.
    fn inside(&self) -> Option<D3D11_BOX> {
        let (mut frame, mut client, mut corner) =
            (RECT::default(), RECT::default(), POINT::default());
        // SAFETY: the calls accept any window handle, and fill structs of the
        // given size.
        unsafe {
            DwmGetWindowAttribute(
                self.window,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut frame).cast(),
                size_of::<RECT>() as u32,
            )
            .ok()?;
            GetClientRect(self.window, &mut client).ok()?;
            ClientToScreen(self.window, &mut corner).ok().ok()?;
        }
        // A maximized window without a frame can stick out of the screen.
        let left = (corner.x - frame.left).max(0);
        let top = (corner.y - frame.top).max(0);
        let right = (corner.x - frame.left + client.right).min(self.size.Width);
        let bottom = (corner.y - frame.top + client.bottom).min(self.size.Height);
        (left < right && top < bottom).then_some(D3D11_BOX {
            left: left as u32,
            top: top as u32,
            front: 0,
            right: right as u32,
            bottom: bottom as u32,
            back: 1,
        })
    }

    fn texture(&self, width: u32, height: u32) -> Result<Texture> {
        let bind = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
        let texture = new_texture(
            &self.device,
            (width, height),
            DXGI_FORMAT_B8G8R8A8_UNORM,
            Some(bind),
        )?;
        Ok(Texture {
            texture,
            width,
            height,
        })
    }

    /// Waits for the first picture.
    pub fn first(&mut self) -> Result<Texture> {
        for _ in 0..TRIES {
            if let Some(texture) = self.next()? {
                return Ok(texture);
            }
            thread::sleep(PAUSE);
        }
        bail!("Windows gave no picture of the macOS window")
    }

    pub fn picture(&mut self) -> Result<Picture> {
        let Texture {
            texture,
            width,
            height,
        } = self.first()?;
        let copy = new_texture(
            &self.device,
            (width, height),
            DXGI_FORMAT_B8G8R8A8_UNORM,
            None,
        )?;
        // SAFETY: both textures have the same size and format.
        unsafe { self.context.CopyResource(&copy, &texture) };
        let mut pixels = Vec::with_capacity((width * height * 3) as usize);
        read(&self.context, &copy, |data, pitch| {
            for row in data.chunks(pitch).take(height as usize) {
                for pixel in row[..width as usize * 4].as_chunks::<4>().0 {
                    pixels.extend_from_slice(&pixel[..3]);
                }
            }
        })?;
        Ok(Picture {
            width,
            height,
            pixels,
        })
    }
}

impl Drop for Grabber {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Makes a texture for the graphics card, or one that the processor can read.
pub fn new_texture(
    device: &ID3D11Device,
    (width, height): (u32, u32),
    format: DXGI_FORMAT,
    bind: Option<u32>,
) -> Result<ID3D11Texture2D> {
    let description = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: match bind {
            Some(_) => D3D11_USAGE_DEFAULT,
            None => D3D11_USAGE_STAGING,
        },
        BindFlags: bind.unwrap_or(0),
        CPUAccessFlags: match bind {
            Some(_) => 0,
            None => D3D11_CPU_ACCESS_READ.0 as u32,
        },
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: the description is complete, and there is no first content.
    unsafe { device.CreateTexture2D(&description, None, Some(&mut texture))? };
    texture.context("the graphics card made no texture")
}

/// Hands over the bytes of a texture that the processor can read, and how many
/// there are for each line.
pub fn read(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    use_bytes: impl FnOnce(&[u8], usize),
) -> Result<()> {
    // SAFETY: Windows says where the bytes are and how many. They stay there
    // until Unmap. A line is never shorter than its pixels.
    unsafe {
        let mut place = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(texture, 0, D3D11_MAP_READ, 0, Some(&mut place))?;
        let bytes = std::slice::from_raw_parts(place.pData.cast::<u8>(), place.DepthPitch as usize);
        use_bytes(bytes, place.RowPitch as usize);
        context.Unmap(texture, 0);
    }
    Ok(())
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Blue, green and red for each pixel.
    pub pixels: Vec<u8>,
}

impl Picture {
    /// Writes a PNG file.
    pub fn save(&self, file: &Path) -> Result<()> {
        let write = || -> windows::core::Result<()> {
            // SAFETY: the buffer has three bytes for each pixel, as the format says.
            unsafe {
                let factory: IWICImagingFactory =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
                let stream = factory.CreateStream()?;
                stream.InitializeFromFilename(&HSTRING::from(file), GENERIC_WRITE.0)?;
                let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
                encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
                let (mut frame, mut options) = (None, None);
                encoder.CreateNewFrame(&mut frame, &mut options)?;
                let frame = frame.ok_or(windows::core::Error::empty())?;
                frame.Initialize(None)?;
                frame.SetSize(self.width, self.height)?;
                let mut format = GUID_WICPixelFormat24bppBGR;
                frame.SetPixelFormat(&mut format)?;
                frame.WritePixels(self.height, self.width * 3, &self.pixels)?;
                frame.Commit()?;
                encoder.Commit()
            }
        };
        write().with_context(|| format!("cannot write {}", file.display()))
    }
}
