//! The editor's tools for the agent. ACP only takes tools as an MCP server, so one is served over HTTP on localhost
//! (Streamable HTTP, plain JSON answers): `tools/call` becomes [`Event::ToolCall`], answered by [`Server::answer`].
//! Every request must carry the random token given to the agent, so other processes and web pages can't read the project
//! through it.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use agent_protocol::{Event, McpTool, ToolCall};
use serde_json::{Value, json};

/// Server name the agent sees.
pub(super) const NAME: &str = "tubruk";
/// Largest request accepted, and longest line of its head.
const MAX_BODY: usize = 1024 * 1024;
const MAX_LINE: u64 = 16 * 1024;
/// A language server that is still indexing may take a while.
const TIMEOUT: Duration = Duration::from_secs(60);

struct Inner {
    token: String,
    tools: Vec<McpTool>,
    /// Calls waiting for the editor, by [`ToolCall::request_id`].
    calls: Mutex<HashMap<String, mpsc::Sender<Result<String, String>>>>,
    next_id: AtomicU64,
    stopped: AtomicBool,
    on_call: Box<dyn Fn(Event) + Send + Sync>,
}

/// Runs until dropped.
pub(super) struct Server {
    inner: Arc<Inner>,
    port: u16,
}

impl Server {
    pub(super) fn start(tools: Vec<McpTool>, on_call: impl Fn(Event) + Send + Sync + 'static) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        // `RandomState` is seeded with random keys from the OS; two hashes = a 128-bit token.
        let token = format!("{:016x}{:016x}", RandomState::new().hash_one(port), RandomState::new().hash_one(std::process::id()));
        let inner = Arc::new(Inner { token, tools, calls: Mutex::default(), next_id: AtomicU64::new(1), stopped: AtomicBool::new(false), on_call: Box::new(on_call) });
        let server = inner.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if server.stopped.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let server = server.clone();
                std::thread::spawn(move || server.serve(stream));
            }
        });
        Ok(Server { inner, port })
    }

    /// Entry for `mcpServers` of `session/new` and `session/load`.
    pub(super) fn config(&self) -> Value {
        json!({
            "type": "http",
            "name": NAME,
            "url": format!("http://127.0.0.1:{}/mcp", self.port),
            "headers": [{"name": "Authorization", "value": format!("Bearer {}", self.inner.token)}],
        })
    }

    pub(super) fn answer(&self, call: &ToolCall, result: Result<String, String>) {
        if let Some(tx) = self.inner.calls.lock().unwrap().remove(&call.request_id) {
            let _ = tx.send(result);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.inner.stopped.store(true, Ordering::Relaxed);
        self.inner.calls.lock().unwrap().clear();
        // Wakes the listener so its thread ends.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
    }
}

/// One line of the request head without its line ending; `None` = closed, too long, or not text.
fn read_line(input: &mut impl BufRead) -> Option<String> {
    let mut line = String::new();
    let read = input.by_ref().take(MAX_LINE).read_line(&mut line).ok()?;
    (read > 0 && line.ends_with('\n')).then(|| line.trim_end().to_string())
}

impl Inner {
    /// Requests of one connection, one after another. `None` = closed or broken.
    fn serve(&self, stream: TcpStream) -> Option<()> {
        let mut output = stream.try_clone().ok()?;
        let mut input = BufReader::new(stream);
        while !self.stopped.load(Ordering::Relaxed) {
            let request = read_line(&mut input)?;
            let (mut length, mut token) = (Some(0usize), String::new());
            loop {
                let line = read_line(&mut input)?;
                let Some((name, value)) = line.split_once(':') else { break };
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => length = value.trim().parse().ok(),
                    // ponytail: chunked bodies are refused; `agy` sends the length.
                    "transfer-encoding" => length = None,
                    "authorization" => token = value.trim().to_string(),
                    _ => {}
                }
            }
            let allowed = token.strip_prefix("Bearer ") == Some(self.token.as_str());
            let Some(length) = length.filter(|l| allowed && *l <= MAX_BODY) else {
                // The body is left unread, so the connection can't be used any further.
                let status = if allowed { "413 Content Too Large" } else { "401 Unauthorized" };
                return write!(output, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").ok();
            };
            let mut body = vec![0; length];
            input.read_exact(&mut body).ok()?;
            let (status, answer) = match request.starts_with("POST ") {
                true => match serde_json::from_slice::<Value>(&body) {
                    Ok(message) => match self.handle(&message) {
                        Some(answer) => ("200 OK", answer.to_string()),
                        None => ("202 Accepted", String::new()),
                    },
                    Err(_) => ("400 Bad Request", String::new()),
                },
                // No event stream (GET) and no session to end (DELETE).
                false => ("405 Method Not Allowed", String::new()),
            };
            write!(output, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}", answer.len()).ok()?;
        }
        Some(())
    }

    /// Answer to one JSON-RPC message; `None` for notifications.
    fn handle(&self, message: &Value) -> Option<Value> {
        let id = message.get("id").filter(|id| !id.is_null())?;
        let params = &message["params"];
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": params["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": NAME, "version": env!("CARGO_PKG_VERSION")},
            }),
            "ping" => json!({}),
            "tools/list" => {
                let tools = self.tools.iter().map(|t| json!({"name": t.name, "description": t.description, "inputSchema": t.input_schema, "annotations": {"readOnlyHint": true}}));
                json!({"tools": tools.collect::<Vec<_>>()})
            }
            "tools/call" => {
                let (text, is_error) = match self.call(params) {
                    Ok(text) => (text, false),
                    Err(text) => (text, true),
                };
                json!({"content": [{"type": "text", "text": text}], "isError": is_error})
            }
            method => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Method not found: {method}")}})),
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    fn call(&self, params: &Value) -> Result<String, String> {
        let name = params["name"].as_str().unwrap_or_default().to_string();
        if !self.tools.iter().any(|t| t.name == name) {
            return Err(format!("Unknown tool: {name}"));
        }
        let request_id = format!("mcp-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = mpsc::channel();
        self.calls.lock().unwrap().insert(request_id.clone(), tx);
        (self.on_call)(Event::ToolCall(ToolCall { request_id: request_id.clone(), rpc_id: Value::Null, name, arguments: params["arguments"].clone() }));
        let result = rx.recv_timeout(TIMEOUT);
        self.calls.lock().unwrap().remove(&request_id);
        result.unwrap_or_else(|_| Err("The editor did not answer in time.".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> (Arc<Server>, mpsc::Receiver<ToolCall>) {
        let (tx, rx) = mpsc::channel();
        let tool = McpTool { name: "hover".into(), description: "Hover".into(), input_schema: json!({"type": "object"}) };
        let on_call = move |e| {
            if let Event::ToolCall(call) = e {
                tx.send(call).unwrap();
            }
        };
        (Arc::new(Server::start(vec![tool], on_call).unwrap()), rx)
    }

    /// Status line and body of the answer.
    fn post(stream: &mut TcpStream, token: &str, body: &Value) -> (String, String) {
        let body = body.to_string();
        write!(stream, "POST /mcp HTTP/1.1\r\nHost: x\r\nauthorization: Bearer {token}\r\ncontent-length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut input = BufReader::new(stream.try_clone().unwrap());
        let status = read_line(&mut input).unwrap();
        let mut length = 0;
        while let Some((name, value)) = read_line(&mut input).unwrap().split_once(": ") {
            if name == "Content-Length" {
                length = value.parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        input.read_exact(&mut body).unwrap();
        (status, String::from_utf8(body).unwrap())
    }

    #[test]
    fn tools_are_listed_and_called_over_one_connection() {
        let (server, calls) = server();
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port)).unwrap();
        let token = server.inner.token.clone();
        let mut ask = |body: Value| {
            let (status, body) = post(&mut stream, &token, &body);
            (status, serde_json::from_str::<Value>(&body).unwrap_or_default())
        };
        let (status, list) = ask(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
        assert_eq!((status.as_str(), &list["result"]["tools"][0]["name"]), ("HTTP/1.1 200 OK", &json!("hover")));
        assert!(ask(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).0.contains("202"));
        assert_eq!(ask(json!({"jsonrpc": "2.0", "id": 2, "method": "server/discover"})).1["error"]["code"], -32601);
        let editor = server.clone();
        std::thread::spawn(move || {
            let call = calls.recv().unwrap();
            assert_eq!((call.name.as_str(), &call.arguments), ("hover", &json!({"line": 3})));
            editor.answer(&call, Ok("fn main()".into()));
        });
        let (_, result) = ask(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "hover", "arguments": {"line": 3}}}));
        assert_eq!(result["result"], json!({"content": [{"type": "text", "text": "fn main()"}], "isError": false}));
        assert_eq!(ask(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "rm"}})).1["result"]["isError"], true);
    }

    #[test]
    fn requests_without_the_token_are_refused() {
        let (server, calls) = server();
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port)).unwrap();
        let (status, body) = post(&mut stream, "guess", &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "hover"}}));
        assert_eq!((status.as_str(), body.as_str()), ("HTTP/1.1 401 Unauthorized", ""));
        assert!(calls.try_recv().is_err());
    }
}
