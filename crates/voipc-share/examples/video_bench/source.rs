//! Source frames: a scene's video decoded to BGRA at its own size, as a capture hands them over.

use std::io::Read;
use std::process::{Child, ChildStdout, Command, Stdio};

/// The `ffmpeg` binary decoding one scene file to raw BGRA on a pipe.
pub struct Source {
    child: Child,
    out: ChildStdout,
    pub width: u32,
    pub height: u32,
    frame_bytes: usize,
}

impl Source {
    /// `path` decoded at `width` x `height` (the file's own size; the caller knows it from the
    /// scene's name or truth.json), at most `frames` frames.
    pub fn open(path: &str, width: u32, height: u32, frames: Option<u64>) -> Result<Self, String> {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i", path]);
        if let Some(n) = frames {
            cmd.args(["-frames:v", &n.to_string()]);
        }
        // No scaling: the size must be the file's, or ffmpeg's own scaler would stand in for the app's
        cmd.args(["-an", "-f", "rawvideo", "-pix_fmt", "bgra", "-"]);
        let mut child = cmd
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ffmpeg for {path}: {e}"))?;
        let out = child.stdout.take().ok_or("ffmpeg: no stdout")?;
        Ok(Source {
            child,
            out,
            width,
            height,
            frame_bytes: width as usize * height as usize * 4,
        })
    }

    /// The next frame into `buf`; false at the end.
    pub fn next(&mut self, buf: &mut Vec<u8>) -> Result<bool, String> {
        buf.resize(self.frame_bytes, 0);
        let mut got = 0;
        while got < self.frame_bytes {
            match self.out.read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("reading the source: {e}")),
            }
        }
        if got == 0 {
            return Ok(false);
        }
        if got < self.frame_bytes {
            return Err(format!(
                "source frame cut short ({got} of {} bytes): is {}x{} the file's size?",
                self.frame_bytes, self.width, self.height
            ));
        }
        Ok(true)
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
