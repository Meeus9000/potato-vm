//! Records a window as an MP4 file with the encoder of the graphics card.

use std::{
    ffi::{CStr, c_void},
    mem::{ManuallyDrop, transmute},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{
            Direct3D11::*,
            Dxgi::Common::{
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_NV12, DXGI_RATIONAL,
            },
        },
        Media::MediaFoundation::*,
        System::LibraryLoader::{GetProcAddress, LoadLibraryW},
    },
    core::{HRESULT, HSTRING, Interface, PCSTR},
};

use super::{
    grab::{Grabber, Texture, new_texture, read},
    has_space,
    sound::{self, Sound},
};
use crate::window::Window;

const FRAMES: u32 = 30;
/// The largest size that the encoder of every graphics card can do.
const LARGEST: (u32, u32) = (3840, 2160);
const SMALLEST: u32 = 128;
/// Bits for each pixel of each picture. Text stays sharp with this.
const QUALITY: f64 = 0.12;
const SPACE_CHECK: Duration = Duration::from_secs(5);
/// Windows counts the time of a video in these parts of a second.
const TICKS: i64 = 10_000_000;

/// Records until `go_on` says no, or the drive is almost full.
pub fn record(window: &Window, process: u32, file: &Path, go_on: &dyn Fn() -> bool) -> Result<()> {
    let mut grabber = Grabber::new(window, true)?;
    let first = grabber.first()?;
    let size = video_size(first.width, first.height);
    // A Mac without sound is still worth a video.
    let mut sound = Sound::of_process(process).ok();
    let writer = Writer::new(file, size, sound.is_some())?;
    let mut converter = Converter::new(&grabber, &first, size)?;
    let mut picture = Vec::new();
    converter.convert(&grabber, &first, &mut picture)?;

    let start = Instant::now();
    let mut next = 0;
    let mut checked = start;
    while go_on() {
        if let Some(texture) = grabber.next()? {
            if !converter.fits(&texture) {
                converter = Converter::new(&grabber, &texture, size)?;
            }
            converter.convert(&grabber, &texture, &mut picture)?;
        }
        let time = start.elapsed();
        // On a slow PC, some pictures are left out, but the speed stays right.
        let now = (time.as_secs_f64() * f64::from(FRAMES)) as i64;
        if now >= next {
            let at = |frame: i64| frame * TICKS / i64::from(FRAMES);
            writer.add(writer.video, &picture, at(now), at(now + 1) - at(now))?;
            next = now + 1;
        }
        if let (Some(source), Some(stream)) = (&mut sound, writer.sound) {
            source.read(time, |bytes, from, length| {
                let at = |sample: u64| (sample as i64) * TICKS / i64::from(sound::RATE);
                writer.add(stream, bytes, at(from), at(length))
            })?;
        }
        if checked.elapsed() > SPACE_CHECK {
            checked = Instant::now();
            if !file.parent().is_none_or(has_space) {
                break;
            }
        }
        let due = Duration::from_secs_f64(next as f64 / f64::from(FRAMES));
        thread::sleep(due.saturating_sub(start.elapsed()));
    }
    writer.finish()
}

/// Even numbers, as the encoder needs, and not larger than it can do.
fn video_size(width: u32, height: u32) -> (u32, u32) {
    let (most_wide, most_high) = LARGEST;
    let scale = (f64::from(most_wide) / f64::from(width))
        .min(f64::from(most_high) / f64::from(height))
        .min(1.0);
    let even = |length: u32| ((f64::from(length) * scale).round() as u32 / 2 * 2).max(SMALLEST);
    (even(width), even(height))
}

/// Where a picture goes in the video, so that it keeps its shape.
fn fit((width, height): (u32, u32), (wide, high): (u32, u32)) -> RECT {
    let scale = (f64::from(wide) / f64::from(width)).min(f64::from(high) / f64::from(height));
    let new = |length: u32, most: u32| ((f64::from(length) * scale).round() as u32).min(most);
    let (new_width, new_height) = (new(width, wide), new(height, high));
    let (left, top) = ((wide - new_width) / 2, (high - new_height) / 2);
    RECT {
        left: left as i32,
        top: top as i32,
        right: (left + new_width) as i32,
        bottom: (top + new_height) as i32,
    }
}

/// Lets the graphics card turn pictures of one size into those that the encoder
/// takes.
struct Converter {
    from: (u32, u32),
    to: (u32, u32),
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    list: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    result: ID3D11Texture2D,
    output: ID3D11VideoProcessorOutputView,
    copy: ID3D11Texture2D,
}

impl Converter {
    fn new(grabber: &Grabber, first: &Texture, to: (u32, u32)) -> Result<Self> {
        let from = (first.width, first.height);
        let rate = DXGI_RATIONAL {
            Numerator: FRAMES,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: from.0,
            InputHeight: from.1,
            OutputFrameRate: rate,
            OutputWidth: to.0,
            OutputHeight: to.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let device: ID3D11VideoDevice = grabber.device.cast()?;
        let context: ID3D11VideoContext1 = grabber.context.cast()?;
        let target = Some(D3D11_BIND_RENDER_TARGET.0 as u32);
        let result = new_texture(&grabber.device, to, DXGI_FORMAT_NV12, target)?;
        let copy = new_texture(&grabber.device, to, DXGI_FORMAT_NV12, None)?;
        // SAFETY: all structs are complete and live until the calls return.
        unsafe {
            let list = device.CreateVideoProcessorEnumerator(&content)?;
            let processor = device.CreateVideoProcessor(&list, 0)?;
            let mut output = None;
            let view = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            device.CreateVideoProcessorOutputView(&result, &list, &view, Some(&mut output))?;
            context.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            context.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            // Some drivers would "improve" the colors.
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&fit(from, to)));
            Ok(Self {
                from,
                to,
                device,
                context,
                list,
                processor,
                result,
                output: output.context("the graphics card cannot make videos")?,
                copy,
            })
        }
    }

    fn fits(&self, texture: &Texture) -> bool {
        self.from == (texture.width, texture.height)
    }

    /// Puts the picture into `bytes`, first the brightness and then the colors.
    fn convert(&self, grabber: &Grabber, from: &Texture, bytes: &mut Vec<u8>) -> Result<()> {
        let view = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        // SAFETY: the structs are complete, and the view is released below.
        unsafe {
            let mut input = None;
            self.device.CreateVideoProcessorInputView(
                &from.texture,
                &self.list,
                &view,
                Some(&mut input),
            )?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            };
            let done = self.context.VideoProcessorBlt(
                &self.processor,
                &self.output,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            done?;
            grabber.context.CopyResource(&self.copy, &self.result);
        }
        let (width, height) = (self.to.0 as usize, self.to.1 as usize);
        bytes.clear();
        read(&grabber.context, &self.copy, |data, pitch| {
            for row in data.chunks(pitch).take(height + height / 2) {
                bytes.extend_from_slice(&row[..width]);
            }
        })?;
        ensure!(
            bytes.len() == width * height * 3 / 2,
            "the graphics card gave only a part of the picture"
        );
        Ok(())
    }
}

/// The video file.
struct Writer {
    tools: Tools,
    sink: IMFSinkWriter,
    video: u32,
    sound: Option<u32>,
}

impl Writer {
    fn new(file: &Path, (width, height): (u32, u32), with_sound: bool) -> Result<Self> {
        let tools = Tools::load()?;
        let pair = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
        let bits = f64::from(width * height * FRAMES) * QUALITY;
        // SAFETY: every value has the type that its name stands for.
        unsafe {
            let options = tools.attributes()?;
            options.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            let sink = tools
                .sink(file, &options)
                .with_context(|| format!("cannot write {}", file.display()))?;

            let picture = |kind| -> Result<IMFMediaType> {
                let format = tools.media_type()?;
                format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                format.SetGUID(&MF_MT_SUBTYPE, kind)?;
                format.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
                format.SetUINT64(&MF_MT_FRAME_RATE, pair(FRAMES, 1))?;
                format.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                format.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                format.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
                format.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
                format.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                format.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                Ok(format)
            };
            let output = picture(&MFVideoFormat_H264)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bits as u32)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            let video = sink.AddStream(&output)?;
            let input = picture(&MFVideoFormat_NV12)?;
            sink.SetInputMediaType(video, &input, None)
                .context("Windows has no encoder for this video")?;

            let mut sound = None;
            if with_sound {
                let format = |kind| -> Result<IMFMediaType> {
                    let format = tools.media_type()?;
                    format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                    format.SetGUID(&MF_MT_SUBTYPE, kind)?;
                    format.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                    format.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sound::RATE)?;
                    format.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, sound::CHANNELS)?;
                    Ok(format)
                };
                let output = format(&MFAudioFormat_AAC)?;
                output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 20_000)?;
                let input = format(&MFAudioFormat_PCM)?;
                input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, sound::BLOCK as u32)?;
                input.SetUINT32(
                    &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                    sound::RATE * sound::BLOCK as u32,
                )?;
                let stream = sink.AddStream(&output)?;
                sink.SetInputMediaType(stream, &input, None)?;
                sound = Some(stream);
            }
            sink.BeginWriting()?;
            Ok(Self {
                tools,
                sink,
                video,
                sound,
            })
        }
    }

    fn add(&self, stream: u32, bytes: &[u8], time: i64, length: i64) -> Result<()> {
        // SAFETY: Windows gives a buffer of at least the asked size, and it is
        // locked while the bytes are copied.
        unsafe {
            let buffer = self.tools.buffer(bytes.len() as u32)?;
            let mut place = std::ptr::null_mut();
            buffer.Lock(&mut place, None, None)?;
            place.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            let sample = self.tools.sample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(length)?;
            self.sink.WriteSample(stream, &sample)?;
        }
        Ok(())
    }

    fn finish(self) -> Result<()> {
        // SAFETY: nothing uses the file after this.
        unsafe { self.sink.Finalize() }.context("cannot finish the video")
    }
}

/// The parts of Media Foundation that make objects. Some editions of Windows do
/// not have it, and `potato` must start there too, so it is looked up here
/// instead of linked.
struct Tools {
    attributes: MakeSized,
    media_type: Make,
    sample: Make,
    buffer: MakeBuffer,
    sink: MakeSink,
}

type Function = unsafe extern "system" fn() -> isize;
type Start = unsafe extern "system" fn(u32, u32) -> HRESULT;
type Make = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type MakeSized = unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT;
type MakeBuffer = unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT;
type MakeSink =
    unsafe extern "system" fn(*const u16, *mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;

impl Tools {
    fn load() -> Result<Self> {
        const MISSING: &str = "this edition of Windows cannot make videos; install the \
            Media Feature Pack in Windows' optional features";
        let find = |library: &str, name: &CStr| -> Result<Function> {
            // SAFETY: both names end with a zero.
            unsafe {
                let library = LoadLibraryW(&HSTRING::from(library)).context(MISSING)?;
                GetProcAddress(library, PCSTR(name.as_ptr().cast())).context(MISSING)
            }
        };
        let platform = |name| find("mfplat.dll", name);
        // SAFETY: the functions have these signatures.
        unsafe {
            transmute::<Function, Start>(platform(c"MFStartup")?)(MF_VERSION, MFSTARTUP_FULL)
                .ok()?;
            let sink = find("mfreadwrite.dll", c"MFCreateSinkWriterFromURL")?;
            Ok(Self {
                attributes: transmute::<Function, MakeSized>(platform(c"MFCreateAttributes")?),
                media_type: transmute::<Function, Make>(platform(c"MFCreateMediaType")?),
                sample: transmute::<Function, Make>(platform(c"MFCreateSample")?),
                buffer: transmute::<Function, MakeBuffer>(platform(c"MFCreateMemoryBuffer")?),
                sink: transmute::<Function, MakeSink>(sink),
            })
        }
    }

    fn attributes(&self) -> Result<IMFAttributes> {
        // SAFETY: the function makes this kind of object, as do the ones below.
        unsafe { made(|object| (self.attributes)(object, 1)) }
    }

    fn media_type(&self) -> Result<IMFMediaType> {
        unsafe { made(|object| (self.media_type)(object)) }
    }

    fn sample(&self) -> Result<IMFSample> {
        unsafe { made(|object| (self.sample)(object)) }
    }

    fn buffer(&self, size: u32) -> Result<IMFMediaBuffer> {
        unsafe { made(|object| (self.buffer)(size, object)) }
    }

    fn sink(&self, file: &Path, options: &IMFAttributes) -> Result<IMFSinkWriter> {
        let name = HSTRING::from(file);
        unsafe {
            made(|object| {
                (self.sink)(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    options.as_raw(),
                    object,
                )
            })
        }
    }
}

/// Takes over the object that a function makes.
///
/// # Safety
///
/// On success, the function must have made an object of the kind `T`.
unsafe fn made<T: Interface>(make: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut object = std::ptr::null_mut();
    make(&mut object).ok()?;
    ensure!(!object.is_null(), "Windows made nothing");
    // SAFETY: see above.
    Ok(unsafe { T::from_raw(object) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_sizes_that_the_encoder_takes() {
        assert_eq!(video_size(1920, 1080), (1920, 1080));
        assert_eq!(video_size(1281, 721), (1280, 720));
        assert_eq!(video_size(5120, 1440), (3840, 1080));
        assert_eq!(video_size(20, 20), (128, 128));
    }

    #[test]
    fn keeps_the_shape_of_the_picture() {
        let area = |from, to| {
            let RECT {
                left,
                top,
                right,
                bottom,
            } = fit(from, to);
            (left, top, right, bottom)
        };
        assert_eq!(area((1280, 720), (1920, 1080)), (0, 0, 1920, 1080));
        assert_eq!(area((1000, 1000), (1920, 1080)), (420, 0, 1500, 1080));
        assert_eq!(area((2000, 500), (1000, 1000)), (0, 375, 1000, 625));
    }
}
