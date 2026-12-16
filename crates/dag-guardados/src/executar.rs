//! Execução de processos externos (yt-dlp, ffmpeg) com tempo limite e saída limitada.

use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// O que o processo fez.
#[derive(Debug)]
pub struct Saida {
    /// `None` quando foi encerrado por sinal ou pelo tempo limite.
    pub codigo: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub estourou_tempo: bool,
}

fn drenar(mut r: impl Read + Send + 'static, limite: usize) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut dentro = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            // Continua lendo depois do limite para o processo nunca travar numa escrita.
            if dentro.len() < limite {
                let cabe = (limite - dentro.len()).min(n);
                dentro.extend_from_slice(&buf[..cabe]);
            }
        }
        dentro
    })
}

/// Roda `cmd` sem entrada, até `tempo`; passado o limite o processo é morto. O stdout guarda no
/// máximo `limite_stdout` bytes; o stderr, 256 KiB.
///
/// # Errors
/// Falha ao iniciar o processo (por exemplo, binário ausente).
pub fn rodar(cmd: &mut Command, tempo: Duration, limite_stdout: usize) -> std::io::Result<Saida> {
    let mut filho = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let out = filho.stdout.take().map(|o| drenar(o, limite_stdout));
    let err = filho.stderr.take().map(|e| drenar(e, 256 * 1024));
    let fim = Instant::now() + tempo;
    let mut estourou = false;
    let status = loop {
        if let Some(s) = filho.try_wait()? {
            break s;
        }
        if Instant::now() >= fim {
            estourou = true;
            let _ = filho.kill();
            break filho.wait()?;
        }
        thread::sleep(Duration::from_millis(25));
    };
    Ok(Saida {
        codigo: if estourou { None } else { status.code() },
        stdout: out.and_then(|h| h.join().ok()).unwrap_or_default(),
        stderr: err.and_then(|h| h.join().ok()).unwrap_or_default(),
        estourou_tempo: estourou,
    })
}
