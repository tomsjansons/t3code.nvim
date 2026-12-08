//! The closed set of protocol errors and their JSON-RPC encoding.
//!
//! Every error a client can see is one of the [`ErrorKind`]s. On the wire it is a JSON-RPC
//! error object whose `code` comes from [`ErrorKind::code`] and whose `data` carries the kind by
//! name (plus the T3 tool, for [`ErrorKind::T3`]), so clients can switch on `data.kind` without
//! memorising numbers.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// JSON-RPC: the frame was not valid JSON.
pub const PARSE_ERROR: i64 = -32700;
/// JSON-RPC: the frame was JSON but not a valid request.
pub const INVALID_REQUEST: i64 = -32600;
/// JSON-RPC: no such method.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC: the method exists, its params don't fit.
pub const INVALID_PARAMS: i64 = -32602;

/// What went wrong, as a client should handle it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// t3code-nvim has no valid T3 sign-in; send `login`.
    NeedLogin,
    /// Client and daemon don't speak the same version; replace the daemon (`shutdown{graceful}`).
    Version,
    /// The frame, the method or its params were wrong, or `hello` didn't come first.
    BadRequest,
    /// No such thread, environment or file.
    NotFound,
    /// t3code-nvim's sign-in allows less than the thread's mode (`t3code-nvim login`, pick Full access).
    ModeDenied,
    /// The T3 server (or SSH) couldn't be reached.
    Transport,
    /// A T3 tool failed; see `tool` and the message.
    T3,
    /// Answering a secret request needs t3code-nvim's own T3 session (T3's WebSocket RPC
    /// refuses the MCP sign-in) on the thread's machine, and there is none or T3 refused it;
    /// send `login{secrets, env}`.
    NeedSecretsLogin,
}

impl ErrorKind {
    /// Every kind.
    pub const ALL: [ErrorKind; 8] = [
        ErrorKind::NeedLogin,
        ErrorKind::Version,
        ErrorKind::BadRequest,
        ErrorKind::NotFound,
        ErrorKind::ModeDenied,
        ErrorKind::Transport,
        ErrorKind::T3,
        ErrorKind::NeedSecretsLogin,
    ];

    /// The JSON-RPC error code for this kind. `BadRequest` uses the standard "invalid request"
    /// code; the more precise standard codes (parse error, unknown method, invalid params) also
    /// map back to `BadRequest`.
    pub fn code(self) -> i64 {
        match self {
            ErrorKind::NeedLogin => -32001,
            ErrorKind::Version => -32002,
            ErrorKind::NotFound => -32003,
            ErrorKind::ModeDenied => -32004,
            ErrorKind::Transport => -32005,
            ErrorKind::T3 => -32006,
            ErrorKind::NeedSecretsLogin => -32007,
            ErrorKind::BadRequest => INVALID_REQUEST,
        }
    }

    /// The kind for a JSON-RPC code; unknown codes read as `T3` (a server-side failure).
    pub fn from_code(code: i64) -> ErrorKind {
        match code {
            PARSE_ERROR | INVALID_REQUEST | METHOD_NOT_FOUND | INVALID_PARAMS => ErrorKind::BadRequest,
            _ => ErrorKind::ALL.into_iter().find(|k| k.code() == code).unwrap_or(ErrorKind::T3),
        }
    }

    /// Its wire name (`need_login`, …).
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::NeedLogin => "need_login",
            ErrorKind::Version => "version",
            ErrorKind::BadRequest => "bad_request",
            ErrorKind::NotFound => "not_found",
            ErrorKind::ModeDenied => "mode_denied",
            ErrorKind::Transport => "transport",
            ErrorKind::T3 => "t3",
            ErrorKind::NeedSecretsLogin => "need_secrets_login",
        }
    }
}

/// A JSON-RPC 2.0 error object, as it travels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RpcError {
    /// The JSON-RPC code ([`ErrorKind::code`], or a standard code for bad frames).
    pub code: i64,
    /// Human-readable text.
    pub message: String,
    /// `{kind, tool?}` for t3code-nvim's errors; anything for others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// A typed protocol error: a kind, a message and, for T3 failures, the tool.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ProtoError {
    /// What kind of failure.
    pub kind: ErrorKind,
    /// Human-readable text.
    pub message: String,
    /// The T3 tool that failed ([`ErrorKind::T3`] and friends).
    pub tool: Option<String>,
    /// The JSON-RPC code to use; defaults to `kind.code()`. Lets `bad_request` carry the
    /// standard parse / unknown-method / invalid-params codes.
    pub code: Option<i64>,
}

impl ProtoError {
    /// An error of `kind`.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> ProtoError {
        ProtoError { kind, message: message.into(), tool: None, code: None }
    }

    /// `bad_request`.
    pub fn bad_request(message: impl Into<String>) -> ProtoError {
        ProtoError::new(ErrorKind::BadRequest, message)
    }

    /// `bad_request` for an unknown method (JSON-RPC "method not found").
    pub fn unknown_method(method: &str) -> ProtoError {
        ProtoError { code: Some(METHOD_NOT_FOUND), ..ProtoError::bad_request(format!("unknown method {method:?}")) }
    }

    /// `bad_request` for params that don't fit the method (JSON-RPC "invalid params").
    pub fn invalid_params(method: &str, why: impl std::fmt::Display) -> ProtoError {
        ProtoError { code: Some(INVALID_PARAMS), ..ProtoError::bad_request(format!("{method}: {why}")) }
    }

    /// A T3 tool failure.
    pub fn t3(tool: impl Into<String>, message: impl Into<String>) -> ProtoError {
        ProtoError { tool: Some(tool.into()), ..ProtoError::new(ErrorKind::T3, message) }
    }

    /// The wire form.
    pub fn to_rpc(&self) -> RpcError {
        let mut data = json!({"kind": self.kind});
        if let Some(t) = &self.tool {
            data["tool"] = t.clone().into();
        }
        RpcError { code: self.code.unwrap_or(self.kind.code()), message: self.message.clone(), data: Some(data) }
    }

    /// Back from the wire: `data.kind` wins, else the code decides.
    pub fn from_rpc(e: &RpcError) -> ProtoError {
        let data = e.data.as_ref();
        let kind = data
            .and_then(|d| d.get("kind"))
            .and_then(|k| serde_json::from_value::<ErrorKind>(k.clone()).ok())
            .unwrap_or_else(|| ErrorKind::from_code(e.code));
        let tool = data.and_then(|d| d.get("tool")).and_then(|t| t.as_str()).map(String::from);
        let code = (e.code != kind.code()).then_some(e.code);
        ProtoError { kind, message: e.message.clone(), tool, code }
    }
}

impl From<ProtoError> for RpcError {
    fn from(e: ProtoError) -> RpcError {
        e.to_rpc()
    }
}
