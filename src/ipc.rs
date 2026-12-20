//! Discord desktop RPC over an explicitly configured Unix socket.
//! See <https://docs.discord.com/developers/topics/rpc>.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::config::DiscordPresenceConfig;
use crate::presence::DiscordActivity;
use crate::transport::{Failure, Operation};

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;
const MAX_FRAME: usize = 64 * 1024;

struct Frame {
    opcode: u32,
    payload: Vec<u8>,
}

impl Frame {
    fn json(opcode: u32, body: Value) -> Result<Self, Failure> {
        Ok(Self {
            opcode,
            payload: serde_json::to_vec(&body)?,
        })
    }

    async fn read(input: &mut (impl AsyncRead + Unpin)) -> Result<Self, Failure> {
        let opcode = input.read_u32_le().await?;
        let len = input.read_u32_le().await? as usize;
        if len > MAX_FRAME || !matches!(opcode, FRAME | CLOSE | PING | PONG) {
            return Err(Failure::Unavailable);
        }
        let mut payload = vec![0; len];
        input.read_exact(&mut payload).await?;
        Ok(Self { opcode, payload })
    }

    async fn write(&self, output: &mut (impl AsyncWrite + Unpin)) -> Result<(), Failure> {
        if self.payload.len() > MAX_FRAME {
            return Err(Failure::Unavailable);
        }
        output.write_u32_le(self.opcode).await?;
        output.write_u32_le(self.payload.len() as u32).await?;
        output.write_all(&self.payload).await?;
        Ok(())
    }

    fn message(&self) -> Result<Value, Failure> {
        let data: Value = serde_json::from_slice(&self.payload)?;
        if self.opcode == CLOSE {
            return Err(remote_error(&data));
        }
        if self.opcode != FRAME || !data.is_object() {
            return Err(Failure::Unavailable);
        }
        if data["evt"] == "ERROR" {
            return Err(remote_error(&data["data"]));
        }
        Ok(data)
    }

    async fn pong(mut self, output: &mut (impl AsyncWrite + Unpin)) -> Result<(), Failure> {
        self.opcode = PONG;
        self.write(output).await
    }
}

fn remote_error(data: &Value) -> Failure {
    match data["code"].as_u64() {
        Some(429 | 40062) => Failure::limited(
            data["retry_after"]
                .as_f64()
                .and_then(|n| Duration::try_from_secs_f64(n).ok()),
        ),
        _ => Failure::Unavailable,
    }
}

async fn handshake(config: &DiscordPresenceConfig) -> Result<UnixStream, Failure> {
    let path = config.ipc_path.as_deref().ok_or(Failure::Unavailable)?;
    let expected_user_id = config.user_id.as_deref().ok_or(Failure::Denied)?;
    let mut socket = UnixStream::connect(path).await?;
    Frame::json(
        HANDSHAKE,
        json!({"v": 1, "client_id": config.application_id}),
    )?
    .write(&mut socket)
    .await?;
    loop {
        let frame = Frame::read(&mut socket).await?;
        if frame.opcode == PING {
            frame.pong(&mut socket).await?;
            continue;
        }
        let ready = frame.message()?;
        if ready["cmd"] != "DISPATCH" || ready["evt"] != "READY" || ready["data"]["v"] != 1 {
            return Err(Failure::Unavailable);
        }
        if ready["data"]["user"]["id"] != expected_user_id {
            return Err(Failure::Denied);
        }
        return Ok(socket);
    }
}

struct Command {
    frame: Frame,
    nonce: String,
    reply: oneshot::Sender<Result<(), Failure>>,
}

impl Command {
    fn new(
        op: Operation<'_>,
        reply: oneshot::Sender<Result<(), Failure>>,
    ) -> Result<Self, Failure> {
        static NEXT_NONCE: AtomicU64 = AtomicU64::new(1);
        let nonce = NEXT_NONCE.fetch_add(1, Ordering::Relaxed).to_string();
        let frame = if matches!(op, Operation::Probe) {
            Frame::json(PING, json!({"nonce": nonce}))?
        } else {
            let mut args = json!({"pid": std::process::id()});
            // As in Discord's reference RPC client, omitting activity clears this PID.
            if let Operation::Update(payload) = op {
                args["activity"] = serde_json::to_value(&payload.activity)?;
            }
            Frame::json(
                FRAME,
                json!({"cmd": "SET_ACTIVITY", "args": args, "nonce": nonce}),
            )?
        };
        Ok(Self {
            frame,
            nonce,
            reply,
        })
    }

    fn verify(&self, response: &Frame) -> Result<(), Failure> {
        if self.frame.opcode == PING && response.opcode == PONG {
            let pong: Value = serde_json::from_slice(&response.payload)?;
            if pong["nonce"] == self.nonce {
                return Ok(());
            }
            return Err(Failure::Unavailable);
        }
        let ack = response.message()?;
        if self.frame.opcode == FRAME
            && ack["cmd"] == "SET_ACTIVITY"
            && ack["nonce"] == self.nonce
            && ack["evt"].is_null()
            && ack["data"]["code"].is_null()
        {
            Ok(())
        } else {
            Err(Failure::Unavailable)
        }
    }
}

/// Keep reading between RPCs. Discord can ping, close or switch accounts while idle.
/// Unexpected dispatches tear down the session and require a fresh identity check.
async fn serve(
    mut socket: UnixStream,
    mut commands: mpsc::Receiver<Command>,
) -> Result<(), Failure> {
    let (mut input, mut output) = socket.split();
    let mut pending = None;
    loop {
        let mut incoming = std::pin::pin!(Frame::read(&mut input));
        let frame = if pending.is_some() {
            incoming.await?
        } else {
            tokio::select! {
                biased;
                frame = &mut incoming => frame?,
                next = commands.recv() => {
                    let Some(command) = next else { return Ok(()) };
                    command.frame.write(&mut output).await?;
                    pending = Some(command);
                    // Continue the same read even when a command arrived mid-frame.
                    incoming.await?
                }
            }
        };
        if frame.opcode == PING {
            frame.pong(&mut output).await?;
            continue;
        }
        let command = pending.take().ok_or(Failure::Unavailable)?;
        let result = command.verify(&frame);
        let _ = command.reply.send(result);
        result?;
    }
}

pub(crate) struct Session {
    commands: mpsc::Sender<Command>,
    task: JoinHandle<()>,
    acknowledged: Option<DiscordActivity>,
}

impl Session {
    async fn open(config: &DiscordPresenceConfig) -> Result<Self, Failure> {
        let socket = handshake(config).await?;
        let (commands, rx) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            let _ = serve(socket, rx).await;
        });
        Ok(Self {
            commands,
            task,
            acknowledged: None,
        })
    }

    async fn send(&self, op: Operation<'_>) -> Result<(), Failure> {
        let (reply, ack) = oneshot::channel();
        let command = Command::new(op, reply)?;
        self.commands
            .send(command)
            .await
            .map_err(|_| Failure::Unavailable)?;
        ack.await.map_err(|_| Failure::Unavailable)?
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The caller serializes exchanges. Cancellation or a failed ACK drops the
/// session. Never replay an ambiguous update on a new connection.
pub(crate) async fn exchange(
    slot: &mut Option<Session>,
    config: &DiscordPresenceConfig,
    op: Operation<'_>,
) -> Result<(), Failure> {
    let mut session = match slot.take() {
        Some(session) if !session.task.is_finished() => {
            // Drain any pending account-change or disconnect event before
            // sharing a title on an existing connection.
            if !matches!(op, Operation::Probe) {
                session.send(Operation::Probe).await?;
            }
            session
        }
        _ => Session::open(config).await?,
    };
    if let Operation::Update(payload) = op {
        if !session
            .acknowledged
            .as_ref()
            .is_some_and(|last| last.same_playback(&payload.activity))
        {
            session.send(op).await?;
            session.acknowledged = Some(payload.activity.clone());
        }
    } else {
        session.send(op).await?;
    }
    if !matches!(op, Operation::Clear) {
        *slot = Some(session);
    }
    Ok(())
}
