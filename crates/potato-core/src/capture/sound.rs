//! Records the sound of one process, and not that of the rest of the PC.

use std::{mem::ManuallyDrop, sync::mpsc, time::Duration};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Media::Audio::*,
        System::{
            Com::{
                BLOB,
                StructuredStorage::{
                    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                },
            },
            Variant::VT_BLOB,
        },
    },
    core::{HRESULT, IUnknown, Interface, Ref, implement},
};

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
/// Bytes for one moment: two for each channel.
pub const BLOCK: usize = 4;
/// Windows keeps this much until it is read, in parts of 100 nanoseconds.
const KEEP: i64 = 10_000_000;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
/// Silence may come without any data. It is filled in when it lasts this long.
const LATE: u64 = RATE as u64 / 5;

pub struct Sound {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    /// How many moments were read or filled in.
    position: u64,
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Answer(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Answer_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

impl Sound {
    /// Needs Windows 10 version 2004 or newer.
    pub fn of_process(process: u32) -> Result<Self> {
        let mut choice = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: process,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        // Windows would free the bytes with this, but they belong to `choice`.
        let choice = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: size_of_val(&choice) as u32,
                            pBlobData: (&raw mut choice).cast(),
                        },
                    },
                    ..Default::default()
                }),
            },
        });
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * BLOCK as u32,
            nBlockAlign: BLOCK as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let (sender, answer) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = Answer(sender).into();
        // SAFETY: the choice and the format are complete, and live until the
        // calls that use them are done.
        unsafe {
            let activation = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*choice),
                &handler,
            )?;
            answer
                .recv_timeout(ANSWER_TIMEOUT)
                .context("Windows does not answer")?;
            let (mut result, mut client) = (HRESULT(0), None::<IUnknown>);
            activation.GetActivateResult(&mut result, &mut client)?;
            result.ok()?;
            let client: IAudioClient = client.context("Windows gave no sound")?.cast()?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                KEEP,
                0,
                &format,
                None,
            )?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self {
                client,
                capture,
                position: 0,
            })
        }
    }

    /// Hands over the new sound: the bytes, when they start and how long they
    /// are. `time` is how long the video is now.
    pub fn read(
        &mut self,
        time: Duration,
        mut write: impl FnMut(&[u8], u64, u64) -> Result<()>,
    ) -> Result<()> {
        // SAFETY: Windows says where the bytes are and how many. They stay
        // there until ReleaseBuffer.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut count, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut count, &mut flags, None, None)?;
                let length = count as usize * BLOCK;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let bytes = if silent || data.is_null() {
                    vec![0; length]
                } else {
                    std::slice::from_raw_parts(data, length).to_vec()
                };
                self.capture.ReleaseBuffer(count)?;
                if count > 0 {
                    write(&bytes, self.position, u64::from(count))?;
                    self.position += u64::from(count);
                }
            }
        }
        let now = (time.as_secs_f64() * f64::from(RATE)) as u64;
        if let Some(missing) = missing(self.position, now) {
            write(&vec![0; missing as usize * BLOCK], self.position, missing)?;
            self.position += missing;
        }
        Ok(())
    }
}

/// How much silence to fill in. Half of the delay stays, for sound that is only
/// late.
fn missing(position: u64, now: u64) -> Option<u64> {
    let late = now.saturating_sub(position);
    (late > LATE).then(|| late - LATE / 2)
}

impl Drop for Sound {
    fn drop(&mut self) {
        // SAFETY: the client is valid as long as this struct.
        let _ = unsafe { self.client.Stop() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_in_only_long_silence() {
        assert_eq!(missing(0, 0), None);
        assert_eq!(missing(500, 100), None);
        assert_eq!(missing(0, LATE), None);
        assert_eq!(
            missing(0, u64::from(RATE)),
            Some(u64::from(RATE) - LATE / 2)
        );
    }
}
