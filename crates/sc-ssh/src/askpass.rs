//! Channel from `ssh` prompts to the GUI.
//!
//! The app runs an [`AskpassServer`] on a local socket (Unix) or named pipe
//! (Windows). Every spawned `ssh` gets `SSH_ASKPASS=ssh-connect-helper` plus an
//! endpoint and a one-time token in its environment. The helper forwards each
//! prompt to the server ([`client_request`]); the server hands it to the GUI
//! as an [`AskRequest`] and writes the answer back.
//!
//! Frames are a big-endian `u32` length followed by the payload, at most
//! [`MAX_FRAME`] bytes. Requests are JSON, responses are one status byte
//! (`1` answer follows, `0` cancelled) and the raw answer, so that secrets
//! never pass through a JSON value.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use interprocess::local_socket::tokio::Stream as AsyncStream;
use interprocess::local_socket::traits::Stream as _;
use interprocess::local_socket::traits::tokio::Listener as _;
use interprocess::local_socket::{ListenerOptions, Name, Stream};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

/// Environment variable with the endpoint (socket path or pipe name).
pub const ENV_ENDPOINT: &str = "SC_ASKPASS_ENDPOINT";
/// Environment variable with the one-time token.
pub const ENV_TOKEN: &str = "SC_ASKPASS_TOKEN";

/// Variables that must not leak into programs the app starts independently.
pub(crate) const INHERITED_VARS: &[&str] = &[
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "SSH_ASKPASS_PROMPT",
    ENV_ENDPOINT,
    ENV_TOKEN,
];

/// Largest accepted frame.
pub const MAX_FRAME: usize = 64 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// What a prompt belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskSource {
    /// The `ssh` process of a tunnel with this id.
    Tunnel(String),
    /// A one-off operation such as `"deploy-key"` or `"ssh-add"`.
    Purpose(String),
}

/// The sort of question `ssh` asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskKind {
    /// "Are you sure you want to continue connecting": accept or reject.
    HostKey {
        /// Fingerprint found in the prompt text, e.g. `SHA256:...`.
        fingerprint: Option<String>,
    },
    /// Password, key passphrase, one-time code or PIN: answer with text.
    Secret,
    /// Yes/no permission question, for example before using a key.
    Confirm,
    /// Information only (`SSH_ASKPASS_PROMPT=none`, e.g. "touch your security
    /// key"): show it until `reply.closed()` resolves. It is never answered.
    Notice,
}

/// A prompt waiting for the user.
#[derive(Debug)]
pub struct AskRequest {
    /// Which tunnel or operation asks.
    pub source: AskSource,
    /// What is asked.
    pub kind: AskKind,
    /// The prompt text from `ssh`.
    pub prompt: String,
    /// Answers the prompt. Dropping it cancels. `reply.closed().await`
    /// resolves when `ssh` no longer waits, so the dialog can be dismissed.
    pub reply: AskReply,
}

/// Answer channel of one [`AskRequest`].
#[derive(Debug)]
pub struct AskReply(oneshot::Sender<Option<Zeroizing<String>>>);

impl AskReply {
    /// Answers yes (host key accepted, permission granted).
    pub fn accept(self) {
        self.send(Some("yes".into()));
    }

    /// Answers no (host key rejected, permission denied).
    pub fn reject(self) {
        self.send(Some("no".into()));
    }

    /// Answers with a secret or text.
    pub fn secret(self, text: String) {
        self.send(Some(text));
    }

    /// Cancels the prompt; `ssh` sees a failing askpass program.
    pub fn cancel(self) {
        self.send(None);
    }

    /// Resolves when `ssh` has stopped waiting for this answer.
    pub async fn closed(&mut self) {
        self.0.closed().await;
    }

    /// Whether `ssh` has stopped waiting.
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    fn send(self, answer: Option<String>) {
        let _ = self.0.send(answer.map(Zeroizing::new));
    }
}

/// Decides the kind of a prompt from its text and `SSH_ASKPASS_PROMPT`.
pub fn classify(prompt: &str, mode: Option<&str>) -> AskKind {
    match mode {
        Some("none") => AskKind::Notice,
        Some("confirm") => AskKind::Confirm,
        _ if prompt.contains("(yes/no") => AskKind::HostKey {
            fingerprint: extract_fingerprint(prompt),
        },
        _ => AskKind::Secret,
    }
}

/// The first `SHA256:` or `MD5:` fingerprint in a host key prompt.
pub fn extract_fingerprint(prompt: &str) -> Option<String> {
    prompt
        .split_whitespace()
        .find(|word| word.starts_with("SHA256:") || word.starts_with("MD5:"))
        .map(|word| word.trim_end_matches(['.', ',', ')', '?']).to_owned())
}

#[derive(Serialize, Deserialize)]
struct WireRequest {
    token: String,
    prompt: String,
    mode: Option<String>,
}

/// Compares in time independent of where the inputs differ.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

struct Shared {
    tokens: Mutex<Vec<(String, AskSource)>>,
    requests: mpsc::Sender<AskRequest>,
}

impl Shared {
    fn lookup(&self, token: &str) -> Option<AskSource> {
        let tokens = self.tokens.lock().ok()?;
        // Visit every entry so that timing does not reveal a partial match.
        let mut found = None;
        for (known, source) in tokens.iter() {
            if ct_eq(known.as_bytes(), token.as_bytes()) {
                found = Some(source.clone());
            }
        }
        found
    }
}

/// Stops the accept loop and removes the socket directory when the last
/// [`AskpassServer`] clone is dropped.
struct Cleanup {
    task: tokio::task::AbortHandle,
    dir: Option<PathBuf>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.task.abort();
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// The app side of the askpass channel. Cheap to clone.
#[derive(Clone)]
pub struct AskpassServer {
    shared: Arc<Shared>,
    helper: PathBuf,
    endpoint: String,
    _cleanup: Arc<Cleanup>,
}

impl AskpassServer {
    /// Starts listening. Must be called inside a tokio runtime.
    ///
    /// Returns the server and the stream of prompts for the GUI.
    pub fn start(helper: PathBuf) -> io::Result<(Self, mpsc::Receiver<AskRequest>)> {
        Self::start_in(None, helper)
    }

    /// [`start`](Self::start) with the directory for the socket given
    /// (Unix; default `XDG_RUNTIME_DIR`, else the temp dir).
    pub fn start_in(
        base: Option<&Path>,
        helper: PathBuf,
    ) -> io::Result<(Self, mpsc::Receiver<AskRequest>)> {
        let (dir, endpoint) = new_endpoint(base)?;
        let options = ListenerOptions::new().name(endpoint_name(&endpoint)?);
        #[cfg(windows)]
        let options = owner_only(options)?;
        let listener = options.create_tokio()?;
        let (tx, rx) = mpsc::channel(16);
        let shared = Arc::new(Shared {
            tokens: Mutex::new(Vec::new()),
            requests: tx,
        });
        let accept_shared = shared.clone();
        let task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok(stream) => {
                        let shared = accept_shared.clone();
                        tokio::spawn(async move {
                            if let Err(err) = handle(shared, stream).await {
                                tracing::debug!("askpass connection ended: {err}");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!("askpass accept failed: {err}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        });
        let server = Self {
            shared,
            helper,
            endpoint,
            _cleanup: Arc::new(Cleanup {
                task: task.abort_handle(),
                dir,
            }),
        };
        Ok((server, rx))
    }

    /// A fresh token for one spawned process. The token stops working when
    /// the returned session is dropped, so keep it as long as that process runs.
    pub fn session(&self, source: AskSource) -> AskpassSession {
        let mut raw = [0u8; 16];
        if getrandom::fill(&mut raw).is_err() {
            // No randomness: leave the token unmatched so that nothing is accepted.
            raw = [0; 16];
        }
        let token = data_encoding::HEXLOWER.encode(&raw);
        if !raw.iter().all(|b| *b == 0)
            && let Ok(mut tokens) = self.shared.tokens.lock()
        {
            tokens.push((token.clone(), source));
        }
        AskpassSession {
            shared: self.shared.clone(),
            token,
            helper: self.helper.clone(),
            endpoint: self.endpoint.clone(),
        }
    }
}

/// Token and environment for one spawned `ssh`/`ssh-add` process.
pub struct AskpassSession {
    shared: Arc<Shared>,
    token: String,
    helper: PathBuf,
    endpoint: String,
}

impl AskpassSession {
    /// Sets the askpass environment on a command.
    pub fn apply(&self, cmd: &mut tokio::process::Command) {
        cmd.env("SSH_ASKPASS", &self.helper)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(ENV_ENDPOINT, &self.endpoint)
            .env(ENV_TOKEN, &self.token);
    }
}

impl Drop for AskpassSession {
    fn drop(&mut self) {
        if let Ok(mut tokens) = self.shared.tokens.lock() {
            tokens.retain(|(token, _)| *token != self.token);
        }
    }
}

fn random_hex() -> io::Result<String> {
    let mut raw = [0u8; 8];
    getrandom::fill(&mut raw).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(data_encoding::HEXLOWER.encode(&raw))
}

/// Creates the private directory (Unix) and returns it with the endpoint.
#[cfg(unix)]
fn new_endpoint(base: Option<&Path>) -> io::Result<(Option<PathBuf>, String)> {
    use std::os::unix::fs::DirBuilderExt;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute() && dir.is_dir());
    let base = base
        .map(Path::to_path_buf)
        .or(runtime)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("sc-askpass-{}", random_hex()?));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let endpoint = dir.join("sock").to_string_lossy().into_owned();
    Ok((Some(dir), endpoint))
}

/// Windows: a random pipe name; [`owner_only`] restricts the access.
#[cfg(windows)]
fn new_endpoint(_base: Option<&Path>) -> io::Result<(Option<PathBuf>, String)> {
    Ok((None, format!("ssh-connect-askpass-{}", random_hex()?)))
}

/// Limits the pipe to the current user (the owner) and denies network access.
#[cfg(windows)]
fn owner_only(options: ListenerOptions<'_>) -> io::Result<ListenerOptions<'_>> {
    use interprocess::os::windows::local_socket::ListenerOptionsExt;
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    let descriptor = widestring::u16cstr!("D:P(D;;GA;;;NU)(A;;GA;;;OW)");
    Ok(options.security_descriptor(SecurityDescriptor::deserialize(descriptor)?))
}

#[cfg(unix)]
fn endpoint_name(endpoint: &str) -> io::Result<Name<'static>> {
    use interprocess::local_socket::{GenericFilePath, ToFsName};
    endpoint.to_owned().to_fs_name::<GenericFilePath>()
}

#[cfg(windows)]
fn endpoint_name(endpoint: &str) -> io::Result<Name<'static>> {
    use interprocess::local_socket::{GenericNamespaced, ToNsName};
    endpoint.to_owned().to_ns_name::<GenericNamespaced>()
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Vec<u8>> {
    let len = reader.read_u32().await? as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    writer.write_u32(payload.len() as u32).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

async fn handle(shared: Arc<Shared>, stream: AsyncStream) -> io::Result<()> {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let frame = tokio::time::timeout(REQUEST_TIMEOUT, read_frame(&mut reader))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request timed out"))??;
    let request: WireRequest = serde_json::from_slice(&frame)?;
    let Some(source) = shared.lookup(&request.token) else {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unknown token",
        ));
    };
    let kind = classify(&request.prompt, request.mode.as_deref());
    let notice = kind == AskKind::Notice;
    let confirm = kind == AskKind::Confirm;
    let (tx, mut rx) = oneshot::channel();
    shared
        .requests
        .send(AskRequest {
            source,
            kind,
            prompt: request.prompt,
            reply: AskReply(tx),
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "nobody listens for prompts"))?;

    // The helper never sends anything after its request; a read returning
    // means that ssh ended it, so stop waiting for the GUI.
    let mut probe = [0u8; 1];
    if notice {
        // Keep the reply alive: its sender closes when this connection ends.
        let _reply_receiver = rx;
        let _ = reader.read(&mut probe).await;
        return Ok(());
    }
    let answer = tokio::select! {
        answer = &mut rx => answer.ok().flatten(),
        _ = reader.read(&mut probe) => return Ok(()),
    };
    let mut response = Zeroizing::new(Vec::new());
    match answer {
        // Permission questions are answered by the exit status alone.
        Some(text) if confirm && *text == "no" => response.push(0),
        Some(text) => {
            response.push(1);
            response.extend_from_slice(text.as_bytes());
        }
        None => response.push(0),
    }
    write_frame(&mut writer, &response).await
}

/// Helper side: sends one prompt and waits for the answer.
///
/// `None` means cancelled (or, for notices, that the server went away).
/// `mode` is the value of `SSH_ASKPASS_PROMPT`.
pub fn client_request(
    endpoint: &str,
    token: &str,
    prompt: &str,
    mode: Option<&str>,
) -> io::Result<Option<Zeroizing<String>>> {
    let mut stream = Stream::connect(endpoint_name(endpoint)?)?;
    let request = serde_json::to_vec(&WireRequest {
        token: token.to_owned(),
        prompt: prompt.to_owned(),
        mode: mode.map(str::to_owned),
    })?;
    if request.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "prompt too large",
        ));
    }
    stream.write_all(&(request.len() as u32).to_be_bytes())?;
    stream.write_all(&request)?;
    stream.flush()?;

    let mut len = [0u8; 4];
    if stream.read_exact(&mut len).is_err() {
        return Ok(None);
    }
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_FRAME {
        return Ok(None);
    }
    let mut payload = Zeroizing::new(vec![0u8; len]);
    stream.read_exact(&mut payload)?;
    if payload[0] != 1 {
        return Ok(None);
    }
    let text = std::str::from_utf8(&payload[1..])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "answer is not UTF-8"))?;
    Ok(Some(Zeroizing::new(text.to_owned())))
}

/// The whole helper side: reads the environment set by
/// [`AskpassSession::apply`] and `SSH_ASKPASS_PROMPT`.
pub fn client_from_env(prompt: &str) -> io::Result<Option<Zeroizing<String>>> {
    let var = |name: &str| {
        std::env::var(name)
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, format!("{name} is not set")))
    };
    client_request(
        &var(ENV_ENDPOINT)?,
        &var(ENV_TOKEN)?,
        prompt,
        std::env::var("SSH_ASKPASS_PROMPT").ok().as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST_PROMPT: &str = "The authenticity of host 'h (1.2.3.4)' can't be established.\nED25519 key fingerprint is SHA256:abc/def+ghi.\nThis key is not known by any other names.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ";

    #[test]
    fn classification() {
        assert_eq!(
            classify(HOST_PROMPT, None),
            AskKind::HostKey {
                fingerprint: Some("SHA256:abc/def+ghi".into())
            }
        );
        assert_eq!(classify("user@h's password: ", None), AskKind::Secret);
        assert_eq!(
            classify("Enter passphrase for key: ", None),
            AskKind::Secret
        );
        assert_eq!(
            classify("Allow use of key?", Some("confirm")),
            AskKind::Confirm
        );
        assert_eq!(
            classify("Confirm user presence", Some("none")),
            AskKind::Notice
        );
        assert_eq!(
            extract_fingerprint("fingerprint is MD5:aa:bb:cc."),
            Some("MD5:aa:bb:cc".into())
        );
        assert_eq!(extract_fingerprint("nothing here"), None);
    }

    #[test]
    fn constant_time_compare() {
        assert!(ct_eq(b"abcd", b"abcd"));
        assert!(!ct_eq(b"abcd", b"abce"));
        assert!(!ct_eq(b"abcd", b"abc"));
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        server: AskpassServer,
        rx: mpsc::Receiver<AskRequest>,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let (server, rx) = AskpassServer::start_in(Some(dir.path()), "/helper".into()).unwrap();
        Fixture {
            _dir: dir,
            server,
            rx,
        }
    }

    fn token_of(session: &AskpassSession) -> String {
        session.token.clone()
    }

    #[cfg(unix)]
    #[test]
    fn socket_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let (server, _rx) = AskpassServer::start_in(Some(dir.path()), "/helper".into()).unwrap();
        let socket = PathBuf::from(&server.endpoint);
        let mode = socket
            .parent()
            .unwrap()
            .metadata()
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        drop(server);
        assert!(
            !socket.exists(),
            "directory is removed with the last server clone"
        );
    }

    #[tokio::test]
    async fn secret_round_trip_and_cancel() {
        let mut fx = fixture();
        let session = fx.server.session(AskSource::Tunnel("t1".into()));
        let (endpoint, token) = (fx.server.endpoint.clone(), token_of(&session));

        let (e, t) = (endpoint.clone(), token.clone());
        let client =
            tokio::task::spawn_blocking(move || client_request(&e, &t, "password: ", None));
        let request = fx.rx.recv().await.unwrap();
        assert_eq!(request.source, AskSource::Tunnel("t1".into()));
        assert_eq!(request.kind, AskKind::Secret);
        assert_eq!(request.prompt, "password: ");
        request.reply.secret("hunter2".into());
        assert_eq!(
            client
                .await
                .unwrap()
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("hunter2")
        );

        let (e, t) = (endpoint.clone(), token.clone());
        let client =
            tokio::task::spawn_blocking(move || client_request(&e, &t, "password: ", None));
        fx.rx.recv().await.unwrap().reply.cancel();
        assert!(client.await.unwrap().unwrap().is_none());

        // A dropped reply also cancels.
        let (e, t) = (endpoint, token);
        let client =
            tokio::task::spawn_blocking(move || client_request(&e, &t, "password: ", None));
        drop(fx.rx.recv().await.unwrap());
        assert!(client.await.unwrap().unwrap().is_none());
    }

    #[tokio::test]
    async fn host_key_and_confirm_answers() {
        let mut fx = fixture();
        let session = fx.server.session(AskSource::Purpose("deploy-key".into()));
        let (endpoint, token) = (fx.server.endpoint.clone(), token_of(&session));

        let (e, t) = (endpoint.clone(), token.clone());
        let client = tokio::task::spawn_blocking(move || client_request(&e, &t, HOST_PROMPT, None));
        let request = fx.rx.recv().await.unwrap();
        assert!(matches!(request.kind, AskKind::HostKey { .. }));
        request.reply.reject();
        assert_eq!(
            client
                .await
                .unwrap()
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("no")
        );

        let (e, t) = (endpoint, token);
        let client =
            tokio::task::spawn_blocking(move || client_request(&e, &t, "Allow?", Some("confirm")));
        let request = fx.rx.recv().await.unwrap();
        assert_eq!(request.kind, AskKind::Confirm);
        request.reply.reject();
        assert!(
            client.await.unwrap().unwrap().is_none(),
            "confirm: no is a failing exit"
        );
    }

    #[tokio::test]
    async fn notice_stays_until_the_helper_is_gone() {
        let mut fx = fixture();
        let session = fx.server.session(AskSource::Purpose("x".into()));
        let mut stream = Stream::connect(endpoint_name(&fx.server.endpoint).unwrap()).unwrap();
        let request = serde_json::to_vec(&WireRequest {
            token: token_of(&session),
            prompt: "Confirm user presence".into(),
            mode: Some("none".into()),
        })
        .unwrap();
        stream
            .write_all(&(request.len() as u32).to_be_bytes())
            .unwrap();
        stream.write_all(&request).unwrap();
        let mut notice = fx.rx.recv().await.unwrap();
        assert_eq!(notice.kind, AskKind::Notice);
        assert!(!notice.reply.is_closed());
        drop(stream);
        tokio::time::timeout(Duration::from_secs(5), notice.reply.closed())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn unknown_and_expired_tokens_are_refused() {
        let mut fx = fixture();
        let endpoint = fx.server.endpoint.clone();
        let session = fx.server.session(AskSource::Purpose("x".into()));
        let token = token_of(&session);
        drop(session);
        for bad in [token, "0".repeat(32), String::new()] {
            let e = endpoint.clone();
            let outcome = tokio::task::spawn_blocking(move || client_request(&e, &bad, "p", None))
                .await
                .unwrap();
            assert!(matches!(outcome, Ok(None) | Err(_)));
        }
        assert!(fx.rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn oversized_frames_are_refused() {
        let mut fx = fixture();
        let _session = fx.server.session(AskSource::Purpose("x".into()));
        let mut stream = Stream::connect(endpoint_name(&fx.server.endpoint).unwrap()).unwrap();
        stream
            .write_all(&((MAX_FRAME as u32) + 1).to_be_bytes())
            .unwrap();
        let mut buf = [0u8; 1];
        let n = tokio::task::spawn_blocking(move || stream.read(&mut buf).unwrap_or(0))
            .await
            .unwrap();
        assert_eq!(n, 0, "server closes without an answer");
        assert!(fx.rx.try_recv().is_err());
    }
}
