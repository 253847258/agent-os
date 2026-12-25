// ais-rpc：服务间 JSON RPC over Unix socket（NDJSON 分帧）。
// 对齐 docs/ADR-0010。MVP：标准库 UnixListener + 每连接一个处理线程，无异步运行时。
//
// 协议（一行一帧，NDJSON）：
//   请求：{"id":"req-uuid","method":"submitTask","params":{...}}
//   响应：{"id":"req-uuid","ok":true,"result":{...}}
//       或 {"id":"req-uuid","ok":false,"error":{"code":"...","message":"..."}}

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};

/// 一条 RPC 请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// 一条 RPC 请求（服务端接收后携带连接，供 handler 直接回写）。
#[derive(Debug)]
pub struct IncomingRequest {
    pub req: Request,
    pub stream: UnixStream,
}

/// 一条 RPC 响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: String,
    pub message: String,
}

impl Response {
    /// 成功响应。
    pub fn ok(id: impl Into<String>, result: Value) -> Self {
        Response { id: id.into(), ok: true, result: Some(result), error: None }
    }

    /// 失败响应。
    pub fn err(id: impl Into<String>, code: impl Into<String>, message: impl Into<String>) -> Self {
        Response {
            id: id.into(),
            ok: false,
            result: None,
            error: Some(RpcError { code: code.into(), message: message.into() }),
        }
    }
}

/// 把一条请求序列化成 NDJSON 帧（含换行）。
pub fn encode_request(req: &Request) -> Vec<u8> {
    let mut s = serde_json::to_string(req).expect("request serialize");
    s.push('\n');
    s.into_bytes()
}

/// 把一条响应序列化成 NDJSON 帧（含换行）。
pub fn encode_response(resp: &Response) -> Vec<u8> {
    let mut s = serde_json::to_string(resp).expect("response serialize");
    s.push('\n');
    s.into_bytes()
}

/// 服务端：绑定 socket 路径并进入「每连接一线程」循环，对每个连接逐行读请求、
/// 逐条回调 `handler` 并回写其结果。
///
/// `handler` 返回 `Result<Value, RpcError>`；`Ok(v)` → 成功响应，`Err(e)` → 失败响应。
/// 返回 `Err` 表示绑定/监听层错误（路径占用、权限等）。
pub fn serve<F>(path: &str, handler: F) -> std::io::Result<()>
where
    F: Fn(&Request) -> Result<Value, RpcError> + Send + Sync + 'static,
{
    // 清理可能残留的旧 socket。
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    let handler = std::sync::Arc::new(handler);

    for stream in listener.incoming() {
        let stream = stream?;
        let handler = handler.clone();
        std::thread::spawn(move || {
            handle_connection(stream, &*handler);
        });
    }
    Ok(())
}

/// 处理单个连接：逐行读 NDJSON 请求，回调 handler，回写响应。
fn handle_connection(stream: UnixStream, handler: &(dyn Fn(&Request) -> Result<Value, RpcError> + Send + Sync)) {
    let write = stream.try_clone().unwrap_or_else(|_| panic!("unix stream clone"));
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break, // EOF
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Request>(trimmed) {
            Ok(req) => match handler(&req) {
                Ok(result) => Response::ok(req.id, result),
                Err(e) => Response::err(req.id, e.code, e.message),
            },
            Err(e) => Response::err("", "ParseError", format!("非法请求 JSON：{e}")),
        };
        let frame = encode_response(&resp);
        let mut w = write.try_clone().unwrap_or_else(|_| panic!("clone"));
        let _ = w.write_all(&frame);
        let _ = w.flush();
    }
}

/// 客户端：连到 socket，发送一条请求并同步等待响应。
pub fn call<T: Serialize>(socket: &str, method: &str, params: T) -> Result<Value, String> {
    let mut stream = UnixStream::connect(socket).map_err(|e| format!("connect {socket}: {e}"))?;
    let req = Request { id: uuid_simple(), method: method.to_string(), params: serde_json::to_value(params).map_err(|e| e.to_string())? };
    stream.write_all(&encode_request(&req)).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    let resp: Response = serde_json::from_str(line.trim()).map_err(|e| format!("响应解析失败：{e}"))?;
    if resp.ok {
        Ok(resp.result.unwrap_or(Value::Null))
    } else {
        let err = resp.error.unwrap_or(RpcError { code: "Unknown".into(), message: "未知错误".into() });
        Err(format!("{}: {}", err.code, err.message))
    }
}

/// 生成一个简单唯一 id（MVP：纳秒时间戳 + 计数器，替代 UUID 依赖）。
fn uuid_simple() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let c = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    format!("{t:x}-{c:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_response_roundtrip_over_socket() {
        // 起服务端：echo 处理（把 params 原样返回）。
        let path = std::env::temp_dir().join(format!("ais-rpc-test-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve(&serve_path, |req| {
                Ok(serde_json::json!({ "echo": req.method.clone(), "params": req.params.clone() }))
            });
        });

        // 等服务端就绪（简单轮询 socket 是否可连）。
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let result = call(&path_s, "ping", serde_json::json!({"a": 1})).expect("call should succeed");
        assert_eq!(result["echo"], "ping");
        assert_eq!(result["params"]["a"], 1);

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    #[test]
    fn handler_error_returns_rpc_error() {
        let path = std::env::temp_dir().join(format!("ais-rpc-test-err-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve(&serve_path, |_req| {
                Err(RpcError { code: "Forbidden".into(), message: "未授权".into() })
            });
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let err = call(&path_s, "danger", serde_json::json!({})).expect_err("应返回错误");
        assert!(err.contains("Forbidden"), "错误信息应含 code，实际: {err}");
        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }
}
