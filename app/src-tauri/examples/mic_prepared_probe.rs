//! Diagnostic (not part of the app): what the opening of the default microphone
//! is made of, and what is left of it when the stream was initialized in advance
//! without being started. Windows shows the microphone in use only for a started
//! stream (`AudioSessionStateActive`). Reads no audio.
//!
//! With a number of seconds: prepared, started, then stopped, that long each, to
//! compare with what Windows says of the program meanwhile.

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use std::{
        thread,
        time::{Duration, Instant},
    };
    use windows::Win32::{
        Foundation::CloseHandle,
        Media::Audio::{
            AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AudioCategory_Speech,
            AudioClientProperties, IAudioClient, IAudioClient2, IAudioSessionControl,
            IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eCommunications,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            },
            Threading::{CreateEventW, WaitForSingleObject},
        },
    };
    use windows::core::Interface;

    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let hold = std::env::args().nth(1).and_then(|value| value.parse().ok());
    let rounds = hold.map_or(vec![0u64, 0, 0, 5, 5, 15], |seconds| vec![seconds]);
    for idle in rounds {
        thread::sleep(Duration::from_secs(1));
        unsafe {
            let started = Instant::now();
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eCapture, eCommunications)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let properties = AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                eCategory: AudioCategory_Speech,
                ..Default::default()
            };
            client
                .cast::<IAudioClient2>()?
                .SetClientProperties(&properties)?;
            let activated = started.elapsed();
            let format = client.GetMixFormat()?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                0,
                0,
                format,
                None,
            )?;
            CoTaskMemFree(Some(format.cast()));
            let event = CreateEventW(None, false, false, None)?;
            client.SetEventHandle(event)?;
            let session: IAudioSessionControl = client.GetService()?;
            let initialized = started.elapsed();
            thread::sleep(Duration::from_secs(idle));
            let state = session.GetState()?;
            let asked = Instant::now();
            client.Start()?;
            let start = asked.elapsed();
            WaitForSingleObject(event, 3000);
            println!(
                "prepared {idle:>2} s before: activate {} ms, initialize {} ms | session before start {state:?} | start {} ms, first packet {} ms after start was asked",
                activated.as_millis(),
                (initialized - activated).as_millis(),
                start.as_millis(),
                asked.elapsed().as_millis(),
            );
            thread::sleep(Duration::from_secs(hold.unwrap_or(0)));
            client.Stop()?;
            thread::sleep(Duration::from_secs(hold.unwrap_or(0)));
            CloseHandle(event)?;
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This probe requires Windows.");
}
