//! JSON-RPC over a child process's standard input and output, one message per line: what
//! Codex's app-server and Muse's `serve` both speak. Answers are matched to requests by id;
//! everything else the program sends (notifications, and requests of its own) arrives in
//! order on [`Rpc::incoming`].

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Something the program sent that was not an answer to us.
#[derive(Clone, Debug)]
pub enum Incoming {
    /// A notification: a method and its params.
    Note { method: String, params: Value },
    /// A request the program waits on an answer to, by [`Rpc::reply`].
    Request { id: Value, method: String, params: Value },
}

type Waiting = Arc<Mutex<HashMap<i64, mpsc::Sender<Result<Value, Value>>>>>;

pub struct Rpc {
    child: Child,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    next: AtomicI64,
    waiting: Waiting,
    pub incoming: mpsc::Receiver<Incoming>,
    /// The end of what the program wrote to its error stream, for saying why it failed.
    errors: Arc<Mutex<String>>,
    /// The longest a request waits for its answer.
    pub timeout: Duration,
}

impl Rpc {
    /// Start `command` and listen to it.
    pub fn spawn(mut command: Command) -> Result<Rpc> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().context("could not start the agent")?;
        let stdin = Arc::new(Mutex::new(Some(child.stdin.take().context("no input")?)));
        let stdout = child.stdout.take().context("no output")?;
        let errors = Arc::new(Mutex::new(String::new()));
        if let Some(mut err) = child.stderr.take() {
            let errors = errors.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = err.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut kept = errors.lock().unwrap_or_else(|p| p.into_inner());
                    kept.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if kept.len() > 16_000 {
                        let cut = kept.len() - 8_000;
                        let cut = (cut..kept.len()).find(|i| kept.is_char_boundary(*i)).unwrap_or(cut);
                        kept.drain(..cut);
                    }
                }
            });
        }
        let waiting: Waiting = Arc::default();
        let (tx, incoming) = mpsc::channel();
        {
            let waiting = waiting.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    let Ok(message) = serde_json::from_str::<Value>(line.trim()) else { continue };
                    let method = message.get("method").and_then(Value::as_str).map(String::from);
                    let id = message.get("id").cloned().filter(|i| !i.is_null());
                    match (method, id) {
                        (Some(method), Some(id)) => {
                            let _ = tx.send(Incoming::Request { id, method, params: message.get("params").cloned().unwrap_or(Value::Null) });
                        }
                        (Some(method), None) => {
                            let _ = tx.send(Incoming::Note { method, params: message.get("params").cloned().unwrap_or(Value::Null) });
                        }
                        (None, Some(id)) => {
                            let answer = match message.get("error") {
                                Some(e) if !e.is_null() => Err(e.clone()),
                                _ => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            if let Some(waiter) = id.as_i64().and_then(|i| waiting.lock().ok()?.remove(&i)) {
                                let _ = waiter.send(answer);
                            }
                        }
                        (None, None) => {}
                    }
                }
                // Gone: nothing waiting will be answered.
                if let Ok(mut w) = waiting.lock() {
                    w.clear();
                }
            });
        }
        Ok(Rpc { child, stdin, next: AtomicI64::new(1), waiting, incoming, errors, timeout: Duration::from_secs(120) })
    }

    fn write(&self, message: &Value) -> Result<()> {
        let mut stdin = self.stdin.lock().map_err(|_| anyhow!("the agent's input is unavailable"))?;
        let stdin = stdin.as_mut().context("the agent's input is closed")?;
        writeln!(stdin, "{message}").context("the agent stopped listening")?;
        stdin.flush()?;
        Ok(())
    }

    /// Send a request and wait for its answer. An error answer comes back as the error.
    pub fn request(&self, method: &str, params: Value) -> Result<Value> {
        let rx = self.send_request(method, params)?;
        match rx.recv_timeout(self.timeout) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => {
                let message = e.get("message").and_then(Value::as_str).map(String::from).unwrap_or_else(|| e.to_string());
                match e["data"]["kind"].as_str() {
                    Some(kind) => bail!("{message} ({kind})"),
                    None => bail!("{message}"),
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => bail!("the agent did not answer {method} in time"),
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the agent stopped before answering {method}{}", self.said()),
        }
    }

    /// Send a request without waiting: its answer arrives on the receiver.
    pub fn send_request(&self, method: &str, params: Value) -> Result<mpsc::Receiver<Result<Value, Value>>> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        self.waiting.lock().map_err(|_| anyhow!("poisoned"))?.insert(id, tx);
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        Ok(rx)
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<()> {
        // A notification with nothing to say carries no params at all: some programs refuse a null.
        match params {
            Value::Null => self.write(&json!({"jsonrpc": "2.0", "method": method})),
            params => self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params})),
        }
    }

    /// Answer a request the program made.
    pub fn reply(&self, id: &Value, result: Value) -> Result<()> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    pub fn reply_error(&self, id: &Value, code: i64, message: &str) -> Result<()> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
    }

    /// The end of what the program wrote to its error stream, as a clause to add to a message.
    pub fn said(&self) -> String {
        let text = self.errors.lock().map(|e| e.trim().to_string()).unwrap_or_default();
        if text.is_empty() {
            return String::new();
        }
        let tail: String = text.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        format!(": {tail}")
    }

    /// Close the program's input, which it takes as the signal to finish and exit, and give
    /// it `wait` to do so before it is killed.
    pub fn close(&mut self, wait: Duration) {
        if let Ok(mut stdin) = self.stdin.lock() {
            stdin.take();
        }
        let until = std::time::Instant::now() + wait;
        while std::time::Instant::now() < until {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_find_their_requests_and_the_rest_arrives_in_order() {
        // A program that answers each request with its own params, and says something first.
        let script = r#"import sys, json
print(json.dumps({"jsonrpc":"2.0","method":"hello","params":{"n":1}}), flush=True)
print(json.dumps({"jsonrpc":"2.0","id":"s1","method":"ask","params":{}}), flush=True)
for line in sys.stdin:
    m = json.loads(line)
    if "method" in m and "id" in m:
        if m["method"] == "fail":
            print(json.dumps({"jsonrpc":"2.0","id":m["id"],"error":{"code":1,"message":"no"}}), flush=True)
        else:
            print(json.dumps({"jsonrpc":"2.0","id":m["id"],"result":m["params"]}), flush=True)
"#;
        let mut command = Command::new("python3");
        command.args(["-c", script]);
        let rpc = Rpc::spawn(command).unwrap();
        assert_eq!(rpc.request("echo", json!({"a": 2})).unwrap(), json!({"a": 2}));
        assert!(rpc.request("fail", json!({})).unwrap_err().to_string().contains("no"));
        match rpc.incoming.recv_timeout(Duration::from_secs(5)).unwrap() {
            Incoming::Note { method, params } => assert_eq!((method.as_str(), params), ("hello", json!({"n": 1}))),
            other => panic!("{other:?}"),
        }
        match rpc.incoming.recv_timeout(Duration::from_secs(5)).unwrap() {
            Incoming::Request { id, method, .. } => assert_eq!((id, method.as_str()), (json!("s1"), "ask")),
            other => panic!("{other:?}"),
        }
    }
}
