//! Running a program in a child process.
//!
//! The geometry kernel is a large C++ library, and a program written by a
//! model will sooner or later hand it something it crashes or hangs on. Run in
//! a child, that costs one failed build with a message, not the app.

use crate::{Built, Request, ScriptError, evaluate};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const FLAG: &str = "--cad-worker";
static WORKER: OnceLock<PathBuf> = OnceLock::new();

/// Run programs in a child copy of this executable from now on. The executable must call
/// [`run_worker_if_asked`] first thing in `main`.
pub fn use_worker() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = WORKER.set(exe);
    }
}

/// Call at the very start of `main`. When this process was started as a CAD worker it reads
/// one request, answers it and exits; otherwise it turns the worker on and returns.
pub fn run_worker_if_asked() {
    if std::env::args().nth(1).as_deref() != Some(FLAG) {
        use_worker();
        return;
    }
    let mut input = String::new();
    let built = match std::io::stdin().read_to_string(&mut input).ok().and_then(|_| serde_json::from_str::<Request>(&input).ok()) {
        Some(req) => evaluate(&req),
        None => Built { error: Some(ScriptError { message: "the CAD worker was given a request it could not read".into(), line: None }), ..Default::default() },
    };
    let _ = std::io::stdout().write_all(serde_json::to_string(&built).unwrap_or_default().as_bytes());
    let _ = std::io::stdout().flush();
    std::process::exit(0);
}

fn failed(message: String) -> Built {
    Built { error: Some(ScriptError { message, line: None }), ..Default::default() }
}

pub(crate) fn run(req: &Request) -> Built {
    let Some(exe) = WORKER.get() else { return evaluate(req) };
    let started = Instant::now();
    let Ok(mut child) = Command::new(exe).arg(FLAG).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return evaluate(req) };
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let body = serde_json::to_string(req).unwrap_or_default();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(body.as_bytes());
    });
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        out
    });
    // The program has its own time limit; this one catches a kernel that has hung.
    let limit = Duration::from_secs(90);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break None,
        }
    };
    let _ = writer.join();
    let out = reader.join().unwrap_or_default();
    match (status, serde_json::from_str::<Built>(&out)) {
        (Some(s), Ok(built)) if s.success() => built,
        (None, _) => failed(format!("The geometry kernel did not finish within {} seconds and was stopped. A very fine pattern, a huge number of booleans, or a fillet on a complicated solid can do this. Simplify the step the program was on.", limit.as_secs())),
        _ => failed("The geometry kernel crashed while running this program. It gives no detail when that happens. The usual causes are a fillet, chamfer, shell or boolean on geometry it cannot handle: faces lying exactly on each other, a fillet larger than the faces beside it, or a shell on a solid with small features. Build up to the failing step with print() to find it, then change that step.".into()),
    }
}
