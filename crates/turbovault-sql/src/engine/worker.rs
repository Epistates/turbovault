//! The CLI owns its executable, so it can run GlueSQL in a disposable
//! process. No vault handle, tracing configuration or command text is
//! passed through the environment or command line.
use super::*;
use std::io::{self, Read, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Semaphore, SemaphorePermit};

const FLAG: &str = "--internal-sql-worker";
static CLI: AtomicBool = AtomicBool::new(false);
static CHILDREN: Semaphore = Semaphore::const_new(2);
static THREADS: Semaphore = Semaphore::const_new(2);
pub(super) const MAX_INPUT: usize = 64 << 20;
const MAX_OUTPUT: usize = 8 << 20;
type Reply = std::result::Result<Value, String>;

pub(super) fn quiet() -> tracing::subscriber::DefaultGuard {
    tracing::subscriber::set_default(tracing::subscriber::NoSubscriber::default())
}

fn busy() -> Error {
    Error::other("SQL capacity reached. Retry later".to_string())
}

pub(super) async fn thread_slot() -> Result<SemaphorePermit<'static>> {
    tokio::time::timeout(QUERY_TIMEOUT, THREADS.acquire())
        .await
        .map_err(|_| busy())?
        .map_err(|_| busy())
}

pub(super) fn check_length(sql: &str) -> Result<()> {
    if sql.len() > 65536 {
        return Err(Error::validation_error("SQL exceeds 64 KiB".to_string()));
    }
    Ok(())
}

fn too_big() -> Error {
    Error::validation_error("SQL snapshot or result exceeds the byte limit".to_string())
}

pub(super) fn charge(remaining: &mut usize, amount: usize) -> Result<()> {
    *remaining = remaining.checked_sub(amount).ok_or_else(too_big)?;
    Ok(())
}

struct Limited<W>(W, usize);
impl<W: Write> Write for Limited<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.1 < bytes.len() {
            return Err(io::Error::other("SQL byte limit"));
        }
        let n = self.0.write(bytes)?;
        self.1 -= n;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub(super) fn measure(remaining: &mut usize, value: &Value) -> Result<()> {
    let mut writer = Limited(io::sink(), *remaining);
    serde_json::to_writer(&mut writer, value).map_err(|_| too_big())?;
    *remaining = writer.1;
    Ok(())
}

fn encode(value: impl serde::Serialize, limit: usize) -> Result<Vec<u8>> {
    let mut writer = Limited(Vec::new(), limit);
    serde_json::to_writer(&mut writer, &value).map_err(|_| too_big())?;
    Ok(writer.0)
}

impl FrontmatterSqlEngine {
    /// Call once at CLI startup, before installing logging. Return true
    /// when this process has handled a private worker request and must exit.
    #[doc(hidden)]
    pub async fn configure_cli_worker() -> bool {
        if std::env::args_os().nth(1).is_none_or(|arg| arg != FLAG) {
            CLI.store(true, Ordering::Release);
            return false;
        }
        let reply: Reply = run().await.map_err(|e| e.to_string());
        let bytes = encode(reply, MAX_OUTPUT)
            .unwrap_or_else(|_| br#"{"Err":"SQL result exceeds 8 MiB"}"#.to_vec());
        let _ = io::stdout().write_all(&bytes);
        true
    }
}

async fn run() -> Result<Value> {
    let mut bytes = Vec::new();
    io::stdin()
        .take(MAX_INPUT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| too_big())?;
    if bytes.len() > MAX_INPUT {
        return Err(too_big());
    }
    let (sql, snapshot): (String, Snapshot) =
        serde_json::from_slice(&bytes).map_err(|_| too_big())?;
    drop(bytes);
    FrontmatterSqlEngine::build(snapshot)?.query(&sql).await
}

/// A running worker that is killed and reaped on every exit path.
///
/// `kill_on_drop` alone only signals the child and leaves the reaping to
/// tokio's best effort, so a worker abandoned by a timeout or a cancelled
/// call could linger until some later spawn or signal. Dropping this hands
/// the child to a task that kills it and waits for it, so the caller is
/// never held up and the process table is cleaned up.
struct Worker(Option<tokio::process::Child>);

impl Worker {
    fn child(&mut self) -> &mut tokio::process::Child {
        self.0.as_mut().expect("worker is alive until it is reaped")
    }

    /// Wait for a worker that is finishing on its own. It is reaped here,
    /// so dropping the guard afterwards has nothing left to do.
    async fn finish(&mut self) -> io::Result<std::process::ExitStatus> {
        let status = self.child().wait().await?;
        self.0 = None;
        Ok(status)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            // `kill` signals the child and then waits for it to be gone.
            Ok(runtime) => {
                runtime.spawn(async move {
                    let _ = child.kill().await;
                });
            }
            Err(_) => {
                let _ = child.start_kill();
            }
        }
    }
}

pub(super) async fn query(engine: &FrontmatterSqlEngine, sql: &str) -> Result<Value> {
    if !CLI.load(Ordering::Acquire) {
        let result = engine.session().await?.query(sql).await?;
        let mut budget = MAX_OUTPUT;
        measure(&mut budget, &result)?;
        return Ok(result);
    }
    let _permit = CHILDREN.try_acquire().map_err(|_| busy())?;
    let snapshot = engine.snapshot().await?;
    let request = encode((sql, snapshot), MAX_INPUT)?;
    let failed = |_| Error::other("SQL worker interrupted".to_string());
    let child = tokio::process::Command::new(std::env::current_exe().map_err(failed)?)
        .arg(FLAG)
        .env_clear()
        .env("TOKIO_WORKER_THREADS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    let mut child = Worker(Some(child));
    let mut stdin = child.child().stdin.take().expect("piped");
    stdin.write_all(&request).await.map_err(failed)?;
    drop(stdin);
    drop(request);
    let mut output = Vec::new();
    child
        .child()
        .stdout
        .take()
        .expect("piped")
        .take(MAX_OUTPUT as u64 + 1)
        .read_to_end(&mut output)
        .await
        .map_err(failed)?;
    if output.len() > MAX_OUTPUT {
        return Err(too_big());
    }
    if !child.finish().await.map_err(failed)?.success() {
        return Err(Error::other("SQL worker exited early".to_string()));
    }
    serde_json::from_slice::<Reply>(&output)
        .map_err(|_| Error::other("Invalid SQL worker response".to_string()))?
        .map_err(Error::validation_error)
}
