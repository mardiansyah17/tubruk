//! Askpass: git (HTTPS username/password) and ssh (key passphrase, host confirmation) needing a
//! user answer run the editor's own exe as `GIT_ASKPASS`/`SSH_ASKPASS`. That process
//! ([`client_main`]) forwards the prompt over localhost TCP to the editor running git
//! ([`serve`]), waits for the user's answer, then prints it to stdout for git/ssh.
//!
//! One-connection protocol: the client sends `token\nprompt\n`; the server replies `1answer\n` or
//! `0\n` if cancelled. The token is random per editor process so other processes can't use
//! this server to fish for user answers.

use std::hash::{BuildHasher, RandomState};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use futures::channel::{mpsc, oneshot};

/// Environment variable holding the askpass server's `port token`, passed to git processes.
const ENV: &str = "TUBRUK_ASKPASS";

/// (askpass exe, `ENV` value) if the server is running.
static SERVER: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);

/// A git/ssh prompt waiting for the user's answer; dropping `reply` = cancelled.
pub struct Request {
    pub prompt: String,
    pub reply: oneshot::Sender<String>,
}

impl Request {
    /// The answer is secret (password, passphrase, token), so the input should be masked.
    pub fn is_secret(&self) -> bool {
        let p = self.prompt.to_lowercase();
        ["password", "passphrase", "token", "pin"].iter().any(|w| p.contains(w))
    }
}

/// Run the askpass server; prompts from git run by this process arrive through the receiver.
/// `exe` = editor exe, which runs [`client_main`] when invoked as askpass.
pub fn serve(exe: PathBuf) -> std::io::Result<mpsc::UnboundedReceiver<Request>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    // `RandomState` is seeded with random keys from the OS; two hashes = a 128-bit token.
    let token = format!("{:016x}{:016x}", RandomState::new().hash_one(port), RandomState::new().hash_one(std::process::id()));
    let (tx, rx) = mpsc::unbounded();
    *SERVER.lock().unwrap() = Some((exe, format!("{port} {token}")));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (tx, token) = (tx.clone(), token.clone());
            std::thread::spawn(move || answer(stream, &token, &tx));
        }
    });
    Ok(rx)
}

/// Serve one askpass client connection.
fn answer(stream: TcpStream, token: &str, tx: &mpsc::UnboundedSender<Request>) -> Option<()> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    if line.trim_end() != token {
        return None;
    }
    let mut prompt = String::new();
    reader.read_line(&mut prompt).ok()?;
    let (reply, answer) = oneshot::channel();
    tx.unbounded_send(Request { prompt: prompt.trim_end_matches(['\r', '\n']).to_string(), reply }).ok()?;
    let reply = match futures::executor::block_on(answer) {
        Ok(text) => format!("1{text}\n"),
        Err(_) => "0\n".to_string(),
    };
    (&stream).write_all(reply.as_bytes()).ok()
}

/// Askpass environment for git processes (if the server is running).
pub(crate) fn configure(command: &mut Command) {
    let Some((exe, key)) = SERVER.lock().unwrap().clone() else { return };
    command.env("GIT_ASKPASS", &exe).env("SSH_ASKPASS", &exe).env("SSH_ASKPASS_REQUIRE", "force").env(ENV, key);
    // Old ssh only uses SSH_ASKPASS when DISPLAY is set.
    if std::env::var_os("DISPLAY").is_none() {
        command.env("DISPLAY", ":0");
    }
}

/// Called first thing in `main`: if this process was run by git/ssh as askpass
/// (`ENV` set and one prompt argument), forward the prompt to the editor, print the answer, and
/// return the exit code. `None` = run the editor normally.
// ponytail: recognized by `ENV` + one argument, so a git hook running `tubruk file`
// is also treated as askpass; pass a dedicated argument through a wrapper script if that becomes a problem.
pub fn client_main() -> Option<i32> {
    let key = std::env::var(ENV).ok()?;
    let mut args = std::env::args().skip(1);
    let prompt = args.next()?;
    if args.next().is_some() {
        return None;
    }
    Some(match ask(&key, &prompt) {
        Some(text) => {
            let mut out = std::io::stdout();
            if writeln!(out, "{text}").and_then(|_| out.flush()).is_ok() { 0 } else { 1 }
        }
        None => 1,
    })
}

fn ask(key: &str, prompt: &str) -> Option<String> {
    let (port, token) = key.split_once(' ')?;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port.parse().ok()?)).ok()?;
    write!(stream, "{token}\n{}\n", prompt.replace(['\r', '\n'], " ")).ok()?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).ok()?;
    reply.trim_end_matches(['\r', '\n']).strip_prefix('1').map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[test]
    fn askpass_round_trip() {
        let mut rx = serve(PathBuf::from("tubruk")).unwrap();
        let key = SERVER.lock().unwrap().clone().unwrap().1;
        // User answer.
        let user = std::thread::spawn(move || {
            for answer in [Some("secret"), None] {
                let request = futures::executor::block_on(rx.next()).unwrap();
                assert!(request.is_secret());
                assert_eq!(request.prompt, "Enter passphrase for key 'id': ");
                if let Some(a) = answer {
                    request.reply.send(a.to_string()).unwrap();
                }
            }
        });
        assert_eq!(ask(&key, "Enter passphrase for key 'id': ").as_deref(), Some("secret"));
        assert_eq!(ask(&key, "Enter passphrase for key 'id': "), None, "cancelled");
        user.join().unwrap();
        // A wrong token is rejected without reaching the user.
        let (port, _) = key.split_once(' ').unwrap();
        assert_eq!(ask(&format!("{port} wrong"), "Password: "), None);
    }
}
