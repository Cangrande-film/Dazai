//! Plays mp3 bytes through the default output device.

use std::io::Cursor;

#[derive(Default)]
pub struct Player {
    // The stream must stay alive while sounds play; created on first use.
    out: Option<(rodio::OutputStream, rodio::OutputStreamHandle)>,
    sink: Option<rodio::Sink>,
}

impl Player {
    /// Plays at `volume` (0.0–1.0).
    pub fn play(&mut self, bytes: Vec<u8>, volume: f32) -> Result<(), String> {
        if let Some(old) = self.sink.take() {
            old.stop();
        }
        // Open the current default device each time, so a switch (headphones, speakers) is followed.
        self.out = Some(rodio::OutputStream::try_default().map_err(|e| format!("no audio output: {e}"))?);
        let (_, handle) = self.out.as_ref().unwrap();
        let sink = rodio::Sink::try_new(handle).map_err(|e| e.to_string())?;
        let source = rodio::Decoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
        sink.set_volume(volume.clamp(0.0, 1.0));
        sink.append(source);
        self.sink = Some(sink);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore]
    fn fetch_and_decode() {
        use rodio::Source;
        for (w, r) in [("強引", "ごういん"), ("猫", "ねこ")] {
            let bytes = crate::dict::audio(w, r).expect("fetch").expect("recording");
            let d = rodio::Decoder::new(std::io::Cursor::new(bytes.clone())).expect("decode");
            let (rate, ch) = (d.sample_rate(), d.channels());
            let n = d.count();
            println!("{w}: {} bytes, {rate} Hz x{ch}, {n} samples = {:.2}s", bytes.len(), n as f32 / rate as f32 / ch as f32);
        }
    }
}
