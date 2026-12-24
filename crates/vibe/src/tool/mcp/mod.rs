//! One ordered stdio session. Input stays live during calls and writes so
//! disconnect always reaches the owner of the running commands.

mod commands;
mod process;
mod supervisor;
mod wire;

pub use supervisor::{
    SUPERVISED_CHILD_FLAG, SUPERVISED_PARENT_FLAG, SUPERVISOR_FLAG, SUPERVISOR_GRACE_FLAG,
    install_supervised_child, run_process_supervisor,
};

use std::io;
use std::process::ExitCode;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::open::{self, Member};
use crate::signals::{Signals, Stop};
use commands::Commands;
use process::Work;
use wire::{Answer, Empty, Fault, Initialize, Reply};

pub fn run() -> ExitCode {
    let Ok(runtime) = super::runtime() else {
        return ExitCode::FAILURE;
    };
    let result = runtime.block_on(session());
    runtime.shutdown_timeout(super::RUNTIME_END_WAIT);
    result
}

async fn session() -> ExitCode {
    let Ok(mut signals) = Signals::listen(&[Stop::Interrupt, Stop::Terminate, Stop::Hangup]) else {
        return ExitCode::FAILURE;
    };
    let mut work = Work::default();
    let (sender, receiver) = mpsc::channel(16);
    let result = tokio::select! {
        _ = signals.next() => ExitCode::SUCCESS,
        result = input(sender) => result,
        _ = serve(receiver, &mut work) => ExitCode::FAILURE,
    };
    let cleanup_confirmed = work.shutdown().await;
    if cleanup_confirmed {
        result
    } else {
        ExitCode::FAILURE
    }
}

type Frame = Result<Vec<u8>, Fault>;
const LINE_LIMIT: usize = 1024 * 1024;

async fn input(sender: mpsc::Sender<Frame>) -> ExitCode {
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut frame = Ok(Vec::new());
    loop {
        let Ok(chunk) = reader.fill_buf().await else {
            return ExitCode::FAILURE;
        };
        if chunk.is_empty() {
            return ExitCode::SUCCESS;
        }
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let count = end.unwrap_or(chunk.len());
        if let Ok(bytes) = &mut frame {
            if bytes.len() + count > LINE_LIMIT {
                frame = Err(Fault::Invalid);
            } else if let Some(part) = chunk.get(..count) {
                bytes.extend_from_slice(part);
            }
        }
        reader.consume(count + usize::from(end.is_some()));
        if end.is_some() {
            // Never block detection of EOF behind a queue of pipelined calls.
            if sender.try_send(frame).is_err() {
                return ExitCode::FAILURE;
            }
            frame = Ok(Vec::new());
            tokio::task::yield_now().await;
        }
    }
}

async fn serve(mut frames: mpsc::Receiver<Frame>, work: &mut Work) -> io::Result<()> {
    let commands = Commands::new();
    let mut phase = Phase::New;
    let mut stdout = tokio::io::stdout();
    while let Some(frame) = frames.recv().await {
        if let Some(reply) = phase.reply(frame, &commands, work).await {
            let mut line = serde_json::to_vec(&reply)?;
            line.push(b'\n');
            tokio::time::timeout(Duration::from_secs(30), async {
                stdout.write_all(&line).await?;
                stdout.flush().await
            })
            .await??;
        }
    }
    Ok(())
}

enum Phase {
    New,
    Negotiated,
    Ready,
}

words! {
    Method {
        Initialize => "initialize",
        Initialized => "notifications/initialized",
        Ping => "ping",
        List => "tools/list",
        Call => "tools/call",
    }
}

impl Phase {
    async fn reply<'a>(
        &mut self,
        frame: Frame,
        commands: &'a Commands,
        work: &mut Work,
    ) -> Option<Reply<'a>> {
        let request = match frame.and_then(|bytes| wire::request(&bytes)) {
            Ok(request) => request,
            Err(error) => return Some(Reply::new(None, Err(error))),
        };
        let params = request.params.as_deref().map_or("{}", |raw| raw.get());
        let method = Method::of(&request.method);
        let id = match request.id {
            Member::Absent => {
                if method == Some(Method::Initialized)
                    && matches!(self, Self::Negotiated)
                    && open::read_str::<Empty>(params).is_ok()
                {
                    *self = Self::Ready;
                }
                return None;
            }
            Member::Other(_) => return Some(Reply::new(None, Err(Fault::Invalid))),
            Member::Is(id) => id,
        };
        let result = self.answer(method, params, commands, work).await;
        Some(Reply::new(Some(id), result))
    }

    async fn answer<'a>(
        &mut self,
        method: Option<Method>,
        params: &str,
        commands: &'a Commands,
        work: &mut Work,
    ) -> Result<Answer<'a>, Fault> {
        match method.ok_or(Fault::Method)? {
            Method::Initialize if matches!(self, Self::New) => {
                let init = open::read_str::<Initialize>(params).map_err(|_| Fault::Params)?;
                *self = Self::Negotiated;
                Ok(Answer::Initialized(init.negotiate()))
            }
            Method::Initialize => Err(Fault::Invalid),
            Method::Ping => open::read_str(params)
                .map(Answer::Pong)
                .map_err(|_| Fault::Params),
            Method::List | Method::Call if !matches!(self, Self::Ready) => Err(Fault::NotReady),
            Method::List => {
                open::read_str::<Empty>(params).map_err(|_| Fault::Params)?;
                Ok(Answer::List {
                    tools: commands.list(),
                })
            }
            Method::Call => {
                let call = open::read_str(params).map_err(|_| Fault::Params)?;
                commands.call(call, work).await.map(Answer::Call)
            }
            Method::Initialized => Err(Fault::Method),
        }
    }
}
