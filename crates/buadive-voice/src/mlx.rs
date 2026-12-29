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
}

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

    fn request(&mut self, op: u8) -> Result<String> {
        ensure!(!self.failed, "Reload Parakeet in Voice settings");
        let mut packet = Vec::with_capacity(5 + self.pending.len() * 4);
        packet.push(op);
        packet.extend_from_slice(&(self.pending.len() as u32).to_le_bytes());
        for sample in self.pending.drain(..) { packet.extend_from_slice(&sample.to_le_bytes()); }
        self.requests.try_send(packet).map_err(|_| anyhow::anyhow!("Parakeet disconnected"))?;
        self.read(15)?.text.context("Invalid MLX transcript response")
    }

    pub fn begin(&mut self) -> Result<()> {
        self.reset();
        ensure!(!self.failed, "Reload Parakeet in Voice settings");
        self.active = true;
        Ok(())
    }

    pub fn feed(&mut self, samples: &[f32]) -> Result<String> {
        ensure!(self.active, "Parakeet has no active utterance");
        self.pending.extend_from_slice(samples);
        if self.pending.len() >= BLOCK {
            self.latest = self.request(b'P')?;
        }
        Ok(self.latest.clone())
    }

    pub fn finish(&mut self) -> Result<String> {
        ensure!(self.active, "Parakeet has no active utterance");
        let text = self.request(b'F')?;
        self.active = false;
        Ok(text)
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.latest.clear();
        if self.active && !self.failed && self.request(b'R').is_err() {
            self.failed = true;
        }
        self.active = false;
    }
}
