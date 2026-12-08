//! Secret requests on a linked machine: its T3's RPC, reached over SSH like its files and
//! terminals are.
//!
//! The local T3 doesn't relay the RPC to a linked machine, and MCP can't answer a secret card,
//! so t3code-nvim talks to that machine's T3 itself: `server-runtime.json` there says where it
//! listens, `ssh -W` carries the connection, and the session is one issued on that machine
//! (`t3 auth session issue` over ssh), saved here as `rpc-token.<environment id>`.
use crate::DaemonConfig;
use std::path::PathBuf;
use t3code_nvim_model::Env;

/// Prints the machine's `server-runtime.json` (where its T3 listens).
pub const RUNTIME_SCRIPT: &str = r#"f="${T3CODE_HOME:-$HOME/.t3}/userdata/server-runtime.json"
if [ -r "$f" ]; then exec cat "$f"; fi
echo "T3 is not running there (no $f)" >&2
exit 1"#;

/// Runs that machine's `t3` with the arguments given: T3's own wrapper, else `t3` on the
/// `PATH`, else the newest executable T3 installed (non-login shells often lack pnpm's `PATH`).
pub const T3_SCRIPT: &str = r#"h="${T3CODE_HOME:-$HOME/.t3}"
if [ -x "$h/bin/t3" ]; then exec "$h/bin/t3" "$@"; fi
if command -v t3 >/dev/null 2>&1; then exec t3 "$@"; fi
t3=$(ls -d "$h"/runtime/versions/*/t3 2>/dev/null | sort -V | tail -n 1)
if [ -n "$t3" ] && [ -x "$t3" ]; then exec "$t3" "$@"; fi
echo "no t3 CLI there (looked in $h/bin, on the PATH and in $h/runtime/versions)" >&2
exit 127"#;

/// Where t3code-nvim's session for `env` is kept: [`DaemonConfig::rpc_token_file`] for this
/// machine, `rpc-token.<id>` beside it for a linked one.
pub fn token_file(cfg: &DaemonConfig, env: &Env) -> PathBuf {
    if env.local {
        return cfg.rpc_token_file.clone();
    }
    let id: String =
        env.id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let name =
        cfg.rpc_token_file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "rpc-token".into());
    cfg.rpc_token_file.with_file_name(format!("{name}.{id}"))
}

/// The label a session issued on a linked machine shows under in its Settings → Access.
pub fn label() -> String {
    format!("t3code-nvim on {} (secret requests)", t3code_nvim_mcp::paths::hostname())
}

/// From a `server-runtime.json`: the server's origin as its own machine sees it, and the
/// `addr:port` to tunnel to.
pub fn target_of(runtime: &[u8]) -> Result<(String, String), String> {
    let rt: serde_json::Value =
        serde_json::from_slice(runtime).map_err(|e| format!("its server-runtime.json doesn't read: {e}"))?;
    let origin = t3code_nvim_mcp::paths::origin_of(&rt).ok_or("its server-runtime.json names no port")?;
    let origin = origin.trim_end_matches('/');
    let Some(rest) = origin.strip_prefix("http://") else {
        return Err(format!("its T3 serves {origin}; only http:// can be reached"));
    };
    let hostport = rest.split('/').next().unwrap_or(rest);
    let (host, port) = hostport.rsplit_once(':').ok_or_else(|| format!("no port in {origin}"))?;
    if port.parse::<u16>().is_err() {
        return Err(format!("no port in {origin}"));
    }
    // a server listening everywhere is reached on loopback
    let host = match host {
        "" | "0.0.0.0" | "[::]" | "localhost" => "127.0.0.1",
        h => h,
    };
    let target = format!("{host}:{port}");
    Ok((format!("http://{target}"), target))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(id: &str, local: bool) -> Env {
        Env { id: id.into(), label: "box".into(), local }
    }

    #[test]
    fn each_machine_has_its_own_session_file() {
        let cfg = DaemonConfig::with_paths("/s", "/c");
        assert_eq!(token_file(&cfg, &env("L", true)), PathBuf::from("/c/rpc-token"));
        assert_eq!(token_file(&cfg, &env("e-1_x", false)), PathBuf::from("/c/rpc-token.e-1_x"));
        assert_eq!(token_file(&cfg, &env("../up", false)), PathBuf::from("/c/rpc-token.___up"));
    }

    #[test]
    fn the_runtime_file_says_where_to_tunnel() {
        let t = |s: &str| target_of(s.as_bytes());
        assert_eq!(t(r#"{"port": 3773}"#).unwrap(), ("http://127.0.0.1:3773".into(), "127.0.0.1:3773".into()));
        assert_eq!(t(r#"{"origin": "http://0.0.0.0:41/"}"#).unwrap().1, "127.0.0.1:41");
        assert_eq!(t(r#"{"origin": "http://100.64.0.2:41"}"#).unwrap().1, "100.64.0.2:41");
        assert!(t(r#"{"origin": "https://x.example:443"}"#).unwrap_err().contains("only http://"));
        assert!(t(r#"{"port": null}"#).is_err());
        assert!(t("not json").is_err());
        assert!(t(r#"{"origin": "http://host"}"#).is_err());
    }
}
