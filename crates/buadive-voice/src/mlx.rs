//! A single offline process per loaded model. All communication is over private pipes.
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::{Duration, Instant},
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

/// What the process was last asked to do. It answers one request at a time, in order.
#[derive(Clone, Copy, PartialEq)]
enum Job {
    Start,
    Wake,
    Reset,
    Preview,
    Settle,
    Final,
}

struct Request {
    job: Job,
    since: Instant,
    /// Samples of this utterance it covers.
    covers: usize,
    /// The utterance it belongs to. An answer about an earlier one is ignored.
    turn: u32,
}

/// Listening never waits for the model except in `finish`: requests are sent and answers are picked
/// up between microphone frames. A slow or swapped-out model must not delay noticing that the user
/// started or stopped talking.
pub struct Worker {
    child: Child,
    requests: SyncSender<Vec<u8>>,
    replies: Receiver<Result<Reply>>,
    waiting: Option<Request>,
    pending: Vec<f32>,
    active: bool,
    turn: u32,
    latest: String,
    covered: usize,
    /// How long the last preview took. Slow ones run less often.
    cost: Duration,
    /// How much was heard when the user went quiet.
    quiet_at: Option<usize>,
    settled: Option<String>,
    /// The process still holds the audio of a finished utterance.
    reset_due: bool,
    used: Instant,
    restarted: bool,
    pub(crate) failed: bool,
    /// How to start again if the process stalls or is closed by macOS.
    exe: PathBuf,
    spec: String,
    /// Everything heard in this utterance, so a restart loses no words.
    heard: Vec<f32>,
}

/// macOS may have moved an idle model out of memory, and reading it back can take a while.
const REPLY_LIMIT: Duration = Duration::from_secs(30);
const START_LIMIT: Duration = Duration::from_secs(90);
/// While the microphone is on, use the model at least this often so that macOS keeps it in memory.
const KEEP_WARM: Duration = Duration::from_secs(15);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    /// Waits until the model is ready.
    pub fn load(spec: &str) -> Result<Self> {
        let mut worker = Self::start_loading(spec)?;
        while worker.waiting.is_some() {
            worker.wait()?;
        }
        Ok(worker)
    }

    /// Returns at once. Speech heard before the model is ready is kept for it.
    pub fn start_loading(spec: &str) -> Result<Self> {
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
        let now = Instant::now();
        Ok(Self {
            child, requests: tx, replies,
            waiting: Some(Request { job: Job::Start, since: now, covers: 0, turn: 0 }),
            pending: Vec::new(), active: false, turn: 0, latest: String::new(), covered: 0,
            cost: Duration::ZERO, quiet_at: None, settled: None, reset_due: false, used: now,
            restarted: false, failed: false, exe: exe.to_owned(), spec: spec.to_owned(), heard: Vec::new(),
        })
    }

    fn send(&mut self, job: Job) -> Result<()> {
        let (op, audio) = match job {
            Job::Wake => (b'W', false),
            Job::Reset => (b'R', false),
            Job::Preview => (b'P', true),
            Job::Settle => (b'S', true),
            Job::Final => (b'F', true),
            Job::Start => return Ok(()),
        };
        let samples = if audio { std::mem::take(&mut self.pending) } else { Vec::new() };
        let mut packet = Vec::with_capacity(5 + samples.len() * 4);
        packet.push(op);
        packet.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        for sample in samples { packet.extend_from_slice(&sample.to_le_bytes()); }
        ensure!(self.requests.try_send(packet).is_ok(), "Parakeet disconnected");
        self.used = Instant::now();
        self.waiting = Some(Request { job, since: self.used, covers: self.heard.len(), turn: self.turn });
        Ok(())
    }

    /// Takes in the answer to the request that is waiting.
    fn accept(&mut self, reply: Reply) -> Result<Option<String>> {
        let Some(request) = self.waiting.take() else { return Ok(None) };
        if let Some(reason) = reply.error { bail!("Parakeet: {reason}"); }
        if request.job == Job::Start {
            ensure!(reply.ready == Some(true), "Invalid MLX startup response");
            return Ok(None);
        }
        let text = reply.text.context("Invalid MLX transcript response")?;
        if request.turn != self.turn { return Ok(None); }
        match request.job {
            Job::Final => return Ok(Some(text)),
            Job::Preview | Job::Settle => {
                self.cost = request.since.elapsed();
                self.covered = request.covers;
                self.latest = text.trim_end_matches([' ', '.', ',', '?', '!']).to_owned();
                if request.job == Job::Settle && self.quiet_at.is_some_and(|at| request.covers >= at) {
                    self.settled = Some(text);
                }
            }
            _ => {}
        }
        Ok(None)
    }

    fn limit(job: Job) -> Duration {
        if job == Job::Start { START_LIMIT } else { REPLY_LIMIT }
    }

    /// Waits for the answer to the request that is waiting.
    fn wait(&mut self) -> Result<Option<String>> {
        let Some(request) = &self.waiting else { return Ok(None) };
        let left = Self::limit(request.job).saturating_sub(request.since.elapsed());
        let reply = self.replies.recv_timeout(left).context("Parakeet timed out or stopped")??;
        self.accept(reply)
    }

    /// Picks up an answer if there is one, then sends the most useful request.
    fn step(&mut self) -> Result<()> {
        if let Some(request) = &self.waiting {
            match self.replies.try_recv() {
                Ok(reply) => { self.accept(reply?)?; }
                Err(TryRecvError::Empty) => {
                    ensure!(request.since.elapsed() < Self::limit(request.job), "Parakeet timed out");
                    return Ok(());
                }
                Err(TryRecvError::Disconnected) => bail!("Parakeet stopped"),
            }
        }
        if self.reset_due {
            self.reset_due = false;
            return self.send(Job::Reset);
        }
        if !self.active { return Ok(()); }
        if self.quiet_at.is_some() {
            return if self.settled.is_none() { self.send(Job::Settle) } else { Ok(()) };
        }
        // Previews must not take up the whole GPU while a long sentence is spoken.
        let fresh = Duration::from_secs_f32(self.pending.len() as f32 / 16_000.);
        if self.pending.len() >= BLOCK && fresh >= self.cost * 3 { self.send(Job::Preview) } else { Ok(()) }
    }

    /// Replaces a process that failed, once per utterance.
    fn recover(&mut self, error: anyhow::Error) -> Result<()> {
        if self.restarted {
            self.failed = true;
            let _ = self.child.kill();
            return Err(error);
        }
        tracing::warn!("Restarting the Parakeet process: {error:#}");
        let mut fresh = Self::start(&self.exe, &self.spec)?;
        fresh.pending = self.heard.clone();
        fresh.heard = std::mem::take(&mut self.heard);
        fresh.latest = std::mem::take(&mut self.latest);
        (fresh.active, fresh.quiet_at, fresh.turn) = (self.active, self.quiet_at, self.turn);
        fresh.restarted = true;
        // Dropping the old value ends its process.
        *self = fresh;
        Ok(())
    }

    fn pump(&mut self) -> Result<()> {
        ensure!(!self.failed, "Press the mic to start the speech model again");
        self.step().or_else(|e| self.recover(e))
    }

    /// Brings an idle model back into memory without waiting, so the first words are not delayed.
    pub fn wake(&mut self) {
        if self.waiting.is_none() && !self.active && !self.failed && !self.reset_due {
            let _ = self.send(Job::Wake);
        }
    }

    /// Call while the microphone is on and nobody is speaking.
    pub fn keep_warm(&mut self) -> Result<()> {
        self.pump()?;
        if self.used.elapsed() >= KEEP_WARM { self.wake(); }
        Ok(())
    }

    /// The model is still loading, or was moved out of memory and is being read back.
    pub fn slow(&self) -> bool {
        self.waiting.as_ref().is_some_and(|r| r.since.elapsed() > Duration::from_millis(1200))
    }

    pub fn begin(&mut self) -> Result<()> {
        self.reset();
        if self.failed { *self = Self::start(&self.exe, &self.spec)?; }
        self.active = true;
        Ok(())
    }

    /// Returns the words recognized so far.
    pub fn feed(&mut self, samples: &[f32]) -> Result<String> {
        ensure!(self.active, "Parakeet has no active utterance");
        self.pending.extend_from_slice(samples);
        self.heard.extend_from_slice(samples);
        self.pump()?;
        Ok(self.latest.clone())
    }

    /// How many samples of this utterance the recognized words cover.
    pub fn covered(&self) -> usize {
        self.covered
    }

    /// The user went quiet: decode everything now, so the text is ready if they are done.
    pub fn settle(&mut self) {
        if self.quiet_at.is_none() { self.quiet_at = Some(self.heard.len()); }
    }

    /// The user went on talking.
    pub fn resume(&mut self) {
        self.quiet_at = None;
        self.settled = None;
    }

    /// The punctuated text of everything said, once it is ready after `settle`.
    pub fn settled(&self) -> Option<&str> {
        self.settled.as_deref()
    }

    pub fn finish(&mut self) -> Result<String> {
        ensure!(self.active, "Parakeet has no active utterance");
        loop {
            if let Some(text) = self.settled.take() {
                self.reset();
                self.restarted = false;
                return Ok(text);
            }
            let answer = if self.waiting.is_some() {
                self.wait()
            } else if std::mem::take(&mut self.reset_due) {
                self.send(Job::Reset).map(|_| None)
            } else {
                self.send(Job::Final).map(|_| None)
            };
            match answer {
                Ok(Some(text)) => {
                    self.clear();
                    self.restarted = false;
                    return Ok(text);
                }
                Ok(None) => {}
                Err(e) => self.recover(e)?,
            }
        }
    }

    fn clear(&mut self) {
        self.pending.clear();
        self.heard.clear();
        self.latest.clear();
        self.covered = 0;
        self.resume();
        self.active = false;
        self.turn = self.turn.wrapping_add(1);
    }

    pub fn reset(&mut self) {
        if self.active { self.reset_due = true; }
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speaks the worker protocol without a model: the text is the number of samples heard. The
    /// file named by the last argument holds what to do: die at the first preview, or be slow.
    const FAKE: &str = r#"
import json,os,struct,sys,time
def reply(**r): sys.stdout.write(json.dumps(r)+"\n"); sys.stdout.flush()
mode, total = open(sys.argv[-1]).read(), 0
if mode == "slow": time.sleep(.6)
reply(ready=True)
while True:
    head = sys.stdin.buffer.read(5)
    if len(head) < 5: break
    op, n = struct.unpack("<cI", head)
    sys.stdin.buffer.read(4*n)
    if mode == "slow" and op != b"R": time.sleep(.3)
    if op == b"P" and mode == "die":
        open(sys.argv[-1], "w").write("fine"); os._exit(1)
    if op == b"W": reply(text=""); continue
    total = 0 if op == b"R" else total + n
    reply(text=str(total)+("." if op in (b"S", b"F") else ""))
    if op == b"F": total = 0
"#;

    struct Fake(PathBuf);

    impl Fake {
        fn new(name: &str, mode: &str) -> (Self, Worker) {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("buadive-mlx-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let (exe, mark) = (dir.join("python"), dir.join("mode"));
            std::fs::write(&mark, mode).unwrap();
            std::fs::write(dir.join("fake.py"), FAKE).unwrap();
            // Ignores the real worker's arguments except for the last one.
            std::fs::write(&exe, format!(
                "#!/bin/sh\nfor last; do :; done\nexec /usr/bin/env python3 '{}' \"$last\"\n",
                dir.join("fake.py").display(),
            )).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
            let worker = Worker::start(&exe, mark.to_str().unwrap()).unwrap();
            (Self(dir), worker)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn until(worker: &mut Worker, done: impl Fn(&Worker) -> bool) {
        let started = Instant::now();
        while !done(worker) {
            assert!(started.elapsed() < Duration::from_secs(20), "no answer");
            worker.pump().unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_process_that_dies_while_the_user_speaks_is_replaced_without_losing_words() {
        let (_files, mut worker) = Fake::new("dies", "die");
        worker.wake();
        worker.begin().unwrap();
        worker.feed(&vec![0.; BLOCK]).unwrap();
        until(&mut worker, |w| w.latest == BLOCK.to_string());
        assert!(worker.restarted && !worker.failed);
        worker.feed(&[0.; 100]).unwrap();
        assert_eq!(worker.finish().unwrap(), format!("{}.", BLOCK + 100));
        // The next utterance starts from nothing.
        worker.begin().unwrap();
        assert_eq!(worker.finish().unwrap(), "0.");
    }

    #[test]
    fn a_slow_model_never_holds_up_listening_and_keeps_every_word() {
        let (_files, mut worker) = Fake::new("slow", "slow");
        // The user talks at once, before the model has started.
        worker.begin().unwrap();
        let started = Instant::now();
        for _ in 0..60 {
            worker.feed(&[0.; 512]).unwrap();
        }
        assert!(started.elapsed() < Duration::from_millis(150), "{:?}", started.elapsed());
        assert_eq!(worker.finish().unwrap(), format!("{}.", 60 * 512));
    }

    #[test]
    fn a_pause_prepares_the_final_text_and_going_on_discards_it() {
        let (_files, mut worker) = Fake::new("pause", "fine");
        worker.begin().unwrap();
        worker.feed(&[0.; 1000]).unwrap();
        worker.settle();
        until(&mut worker, |w| w.settled().is_some());
        assert_eq!(worker.settled(), Some("1000."));
        worker.resume();
        assert_eq!(worker.settled(), None);
        worker.feed(&[0.; 500]).unwrap();
        worker.settle();
        until(&mut worker, |w| w.settled().is_some());
        let started = Instant::now();
        assert_eq!(worker.finish().unwrap(), "1500.");
        assert!(started.elapsed() < Duration::from_millis(5), "it was ready");
        // Audio of the finished utterance must not leak into the next one.
        worker.begin().unwrap();
        worker.feed(&[0.; 200]).unwrap();
        assert_eq!(worker.finish().unwrap(), "200.");
        // An answer about a dropped utterance is ignored.
        worker.begin().unwrap();
        worker.feed(&vec![0.; BLOCK]).unwrap();
        worker.begin().unwrap();
        worker.feed(&[0.; 300]).unwrap();
        assert_eq!(worker.finish().unwrap(), "300.");
    }
}
