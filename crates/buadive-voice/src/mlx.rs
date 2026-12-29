//! A single offline process per loaded model. All communication is over private pipes.
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    time::Duration,
};

const WORKER: &str = include_str!("parakeet_worker.py");
const BLOCK: usize = 7_680; // 480 ms at 16 kHz

pub fn python() -> Option<PathBuf> {
    let support = buadive_core::paths::local_data_root()?;
    [
        support.join("BUADive-Computer/mlx/bin/python"),
        support.join("Dive/speech/bin/python"),
    ].into_iter().find(|p| p.is_file())
}

#[derive(serde::Deserialize)]
struct Reply {
    ready: Option<bool>,
    text: Option<String>,
    error: Option<String>,
}

pub struct Worker {
    child: Child,
    requests: SyncSender<Vec<u8>>,
    replies: Receiver<Result<Reply>>,
    pending: Vec<f32>,
    active: bool,
    latest: String,
    pub(crate) failed: bool,
    /// How to start again if the process stalls or is closed by macOS.
    exe: PathBuf,
    spec: String,
    /// Everything heard in this utterance, so a restart loses no words.
    heard: Vec<f32>,
    /// A wake-up was sent and its reply has not been read.
    waking: bool,
}

/// macOS may have moved an idle model out of memory, and reading it back can take a while.
const REPLY_SECS: u64 = 30;

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    pub fn load(spec: &str) -> Result<Self> {
        let exe = python().context("Install parakeet-mlx with scripts/setup-mlx.sh or OsmoDive's speech setup")?;
        Self::start(&exe, spec)
    }

    fn start(exe: &Path, spec: &str) -> Result<Self> {
        let mut child = Command::new(exe)
            .args(["-I", "-u", "-c", WORKER, spec])
            .env("HF_HUB_OFFLINE", "1")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().context("Could not start Parakeet MLX")?;
        let mut input = child.stdin.take().context("No MLX input")?;
        let mut output = BufReader::new(child.stdout.take().context("No MLX output")?);
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let (send, replies) = mpsc::channel();
        let mut worker = Self {
            child, requests: tx, replies, pending: Vec::new(),
            active: false, latest: String::new(), failed: false,
            exe: exe.to_owned(), spec: spec.to_owned(), heard: Vec::new(), waking: false,
        };
        // A stalled worker must never pin the capture thread on a blocking pipe write.
        std::thread::Builder::new().name("parakeet-pipe".into()).spawn(move || {
            loop {
                let response = (|| -> Result<Reply> {
                    let mut line = String::new();
                    ensure!(output.read_line(&mut line)? > 0, "Parakeet process exited");
                    Ok(serde_json::from_str(&line)?)
                })();
                let done = response.is_err();
                if send.send(response).is_err() || done { break; }
                let Ok(packet) = rx.recv() else { break };
                if input.write_all(&packet).is_err() { break; }
            }
        })?;
        ensure!(worker.read(90)?.ready == Some(true), "Invalid MLX startup response");
        Ok(worker)
    }

    fn read(&mut self, secs: u64) -> Result<Reply> {
        let result = self.replies.recv_timeout(Duration::from_secs(secs))
            .context("Parakeet timed out or stopped").and_then(|r| r).and_then(|r| {
                if let Some(reason) = &r.error { bail!("Parakeet: {reason}"); }
                Ok(r)
            });
        if result.is_err() {
            self.failed = true;
            let _ = self.child.kill();
        }
        result
    }

    /// Brings an idle model back into memory without waiting, so the first words are not delayed.
    pub fn wake(&mut self) {
        if !self.failed && !self.waking && !self.active {
            self.waking = self.requests.try_send(vec![b'W', 0, 0, 0, 0]).is_ok();
        }
    }

    fn request(&mut self, op: u8) -> Result<String> {
        ensure!(!self.failed, "Reload Parakeet in Voice settings");
        if std::mem::take(&mut self.waking) { self.read(REPLY_SECS)?; }
        let mut packet = Vec::with_capacity(5 + self.pending.len() * 4);
        packet.push(op);
        packet.extend_from_slice(&(self.pending.len() as u32).to_le_bytes());
        for sample in self.pending.drain(..) { packet.extend_from_slice(&sample.to_le_bytes()); }
        if self.requests.try_send(packet).is_err() {
            self.failed = true;
            bail!("Parakeet disconnected");
        }
        self.read(REPLY_SECS)?.text.context("Invalid MLX transcript response")
    }

    /// Starts a new process in place of one that failed.
    fn restart(&mut self) -> Result<()> {
        tracing::warn!("Restarting the Parakeet process");
        let (active, heard) = (self.active, std::mem::take(&mut self.heard));
        let fresh = Self::start(&self.exe.clone(), &self.spec.clone())?;
        // Dropping the old value ends its process.
        *self = fresh;
        (self.active, self.heard) = (active, heard);
        Ok(())
    }

    /// Sends a request, and once more to a new process if the first one failed.
    fn request_or_restart(&mut self, op: u8) -> Result<String> {
        if !self.failed {
            match self.request(op) {
                Ok(text) => return Ok(text),
                Err(e) if !self.failed => return Err(e),
                Err(e) => tracing::warn!("Parakeet failed: {e:#}"),
            }
        }
        self.restart()?;
        self.pending = self.heard.clone();
        self.request(op)
    }

    pub fn begin(&mut self) -> Result<()> {
        self.reset();
        if self.failed { self.restart()?; }
        self.active = true;
        Ok(())
    }

    pub fn feed(&mut self, samples: &[f32]) -> Result<String> {
        ensure!(self.active, "Parakeet has no active utterance");
        self.pending.extend_from_slice(samples);
        self.heard.extend_from_slice(samples);
        if self.pending.len() >= BLOCK {
            self.latest = self.request_or_restart(b'P')?;
        }
        Ok(self.latest.clone())
    }

    pub fn finish(&mut self) -> Result<String> {
        ensure!(self.active, "Parakeet has no active utterance");
        let text = self.request_or_restart(b'F')?;
        self.active = false;
        self.heard.clear();
        Ok(text)
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.heard.clear();
        self.latest.clear();
        if self.active && !self.failed && self.request(b'R').is_err() {
            self.failed = true;
        }
        self.active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speaks the worker protocol without a model: the text is the number of samples heard.
    const FAKE: &str = r#"
import json,os,struct,sys
def reply(**r): sys.stdout.write(json.dumps(r)+"\n"); sys.stdout.flush()
reply(ready=True)
mark, total = sys.argv[-1], 0
while True:
    head = sys.stdin.buffer.read(5)
    if len(head) < 5: break
    op, n = struct.unpack("<cI", head)
    sys.stdin.buffer.read(4*n)
    if op == b"P" and not os.path.exists(mark):
        open(mark, "w").close(); os._exit(1)
    total = 0 if op == b"R" else total + n
    reply(text=str(total))
    if op == b"F": total = 0
"#;

    #[test]
    fn a_process_that_dies_while_the_user_speaks_is_replaced_without_losing_words() {
        let dir = std::env::temp_dir().join(format!("buadive-mlx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, mark) = (dir.join("python"), dir.join("died"));
        let _ = std::fs::remove_file(&mark);
        std::fs::write(dir.join("fake.py"), FAKE).unwrap();
        // Ignores the real worker's arguments except for the last one.
        std::fs::write(&exe, format!(
            "#!/bin/sh\nfor last; do :; done\nexec /usr/bin/env python3 '{}' \"$last\"\n",
            dir.join("fake.py").display(),
        )).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut worker = Worker::start(&exe, mark.to_str().unwrap()).unwrap();
        worker.wake();
        worker.wake();
        worker.begin().unwrap();
        assert_eq!(worker.feed(&vec![0.; BLOCK]).unwrap(), BLOCK.to_string());
        assert!(mark.exists() && !worker.failed);
        worker.feed(&[0.; 100]).unwrap();
        assert_eq!(worker.finish().unwrap(), (BLOCK + 100).to_string());
        // The next utterance starts from nothing.
        worker.begin().unwrap();
        assert_eq!(worker.finish().unwrap(), "0");
        let _ = std::fs::remove_dir_all(dir);
    }
}
