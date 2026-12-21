//! Native Gemma 4 session. Every accepted capture receives a disjoint interval
//! of microphone samples. The C++ worker acknowledges both encoders and KV position.
use anyhow::{Context, Result, ensure};
use opendive_core::{AppConfig, capture::EncodedFrame};
use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

pub(super) const MODEL: &str = "gemma-4-e2b-live";
type Pcm = Zeroizing<Vec<f32>>;
type Request = (String, oneshot::Sender<Result<String>>, std::time::Instant);
pub(super) type Requests = mpsc::Sender<Request>;

struct Worker {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone)]
pub(super) struct Engine(Arc<Mutex<Worker>>);

impl Engine {
    pub fn open(cfg: &AppConfig) -> Result<Option<Self>> {
        if cfg.inference.model != MODEL {
            return Ok(None);
        }
        ensure!(
            !cfg.privacy.require_server_zdr_attestation,
            "Local Gemma cannot provide server attestation"
        );
        let dir = std::env::current_exe()?
            .ancestors()
            .skip(1)
            .map(|p| p.join("omni"))
            .find(|p| p.join("opendive-omni.exe").is_file())
            .context("Run scripts/setup-omni.ps1 first")?;
        let mut child = Command::new(dir.join("opendive-omni.exe"))
            .current_dir(dir)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut w = Worker {
            child,
            input,
            output,
        };
        let mut line = String::new();
        w.output.read_line(&mut line)?;
        ensure!(
            line.trim() == "ready",
            "Gemma failed to load both audio and vision encoders. Check the model files and GPU."
        );
        Ok(Some(Self(Arc::new(Mutex::new(w)))))
    }
    pub fn session(&self) -> (Requests, Session) {
        let (tx, rx) = mpsc::channel();
        (
            tx,
            Session {
                worker: self.clone(),
                rx,
                first: true,
                position: 0,
                pending: None,
            },
        )
    }
}

pub(super) struct Session {
    worker: Engine,
    rx: mpsc::Receiver<Request>,
    first: bool,
    position: usize,
    pending: Option<Request>,
}

impl Session {
    pub fn feed(
        &mut self,
        frame: &EncodedFrame,
        pcm: &[f32],
        captured: std::time::Instant,
    ) -> Result<()> {
        if self.pending.is_none() {
            self.pending = self.rx.try_recv().ok();
        }
        let request = self
            .pending
            .take_if(|(_, _, requested)| captured >= *requested);
        let prompt = request
            .as_ref()
            .map(|r| r.0.as_str())
            .unwrap_or("")
            .replace('<', "(")
            .replace('>', ")");
        ensure!(
            prompt.len() <= 16384 && (1..=160000).contains(&pcm.len()),
            "Live input exceeds buffer"
        );
        let mut w = self.worker.0.lock().unwrap();
        let jpg = frame.jpeg.as_slice();
        let flags = (self.first as u32) * 2 + u32::from(request.is_some());
        for n in [
            jpg.len() as u32,
            pcm.len() as u32,
            prompt.len() as u32,
            flags,
        ] {
            w.input.write_all(&n.to_le_bytes())?;
        }
        w.input.write_all(jpg)?;
        let mut raw = Zeroizing::new(Vec::with_capacity(pcm.len() * 4));
        for value in pcm {
            raw.extend_from_slice(&value.to_le_bytes());
        }
        w.input.write_all(&raw)?;
        w.input.write_all(prompt.as_bytes())?;
        w.input.flush()?;
        let mut line = String::new();
        ensure!(
            w.output.read_line(&mut line)? > 0,
            "Native multimodal worker stopped"
        );
        let mut fields = line.trim_end().splitn(4, ' ');
        let mut count =
            || -> Result<usize> { Ok(fields.next().context("Missing acknowledgement")?.parse()?) };
        let (position, vision, audio) = (count()?, count()?, count()?);
        ensure!(
            vision > 0 && audio > 0 && (position > self.position || self.position > 14800),
            "Incomplete multimodal inference"
        );
        self.first = false;
        self.position = position;
        #[cfg(test)]
        eprintln!(
            "Gemma KV {position} | image {vision} audio {audio} | {} samples",
            pcm.len()
        );
        if let Some((_, tx, _)) = request {
            let value = fields.next().unwrap_or("").trim().to_owned();
            let _ = tx.send(Ok(value));
        }
        Ok(())
    }
}

// The callback writes to this second buffer only during an authorized live turn.
#[derive(Clone, Default)]
pub(super) struct Tap(Arc<Mutex<Option<Pcm>>>);
impl Tap {
    pub fn begin(&self, seed: &[f32]) {
        *self.0.lock().unwrap() = Some(Zeroizing::new(seed.to_vec()));
    }
    pub fn append(&self, data: &[f32]) {
        if let Some(q) = self.0.lock().unwrap().as_mut() {
            if q.len() <= 160000 {
                q.extend_from_slice(data);
            }
        }
    }
    pub fn take(&self) -> Result<Option<Pcm>> {
        let mut guard = self.0.lock().unwrap();
        let q = guard.as_mut().context("Audio stream closed")?;
        ensure!(q.len() <= 160000, "Audio backlog exceeded ten seconds");
        Ok(if q.len() >= 6400 {
            Some(std::mem::take(q))
        } else {
            None
        })
    }
    pub fn close(&self) {
        *self.0.lock().unwrap() = None;
    }
}
