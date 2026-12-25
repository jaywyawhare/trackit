use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::Command;

const PROTOCOLS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

fn tools() -> Value {
    json!([
        {
            "name": "check",
            "description": "Gate code against the TRACKIT baseline. Returns only new findings, each with file, line range, rule, message and a fix hint. Use after editing, before committing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Repository or directory (default: server working directory)."},
                    "base": {"type": "string", "description": "Diff mode: only files changed since this git ref."},
                    "staged": {"type": "boolean", "description": "Analyze the staged index instead of the worktree."},
                    "fail_on": {"type": "string", "enum": ["note", "warning", "error"]}
                }
            }
        },
        {
            "name": "scan",
            "description": "Scan code for complexity, size and duplication findings, most severe first, each with a fix hint.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1, "description": "Most findings to return (default 50)."}
                }
            }
        }
    ])
}

fn arg_str<'a>(args: &'a Value, k: &str) -> Option<&'a str> {
    args.get(k).and_then(Value::as_str)
}

fn tool_result(text: String, structured: Option<Value>, is_error: bool) -> Value {
    let mut v = json!({"content": [{"type": "text", "text": text}], "isError": is_error});
    if let Some(s) = structured {
        v["structuredContent"] = s;
    }
    v
}

fn call(exe: &Path, name: &str, args: &Value) -> Result<Value, (i64, String)> {
    let path = arg_str(args, "path").unwrap_or(".").to_string();
    let argv: Vec<String> = match name {
        "check" => {
            let mut a = vec!["check".to_string(), "--for-agent".into()];
            if let Some(b) = arg_str(args, "base") {
                a.extend(["--base".into(), b.into()]);
            }
            if args.get("staged").and_then(Value::as_bool) == Some(true) {
                a.push("--staged".into());
            }
            if let Some(f) = arg_str(args, "fail_on") {
                a.extend(["--fail-on".into(), f.into()]);
            }
            a.extend(["--".into(), path]);
            a
        }
        "scan" => vec![
            "scan".into(),
            "--json".into(),
            "-".into(),
            "--compact".into(),
            "--".into(),
            path,
        ],
        _ => return Err((-32602, format!("unknown tool {name:?}"))),
    };
    let out = Command::new(exe)
        .args(&argv)
        .output()
        .map_err(|e| (-32603, e.to_string()))?;
    let code = out.status.code().unwrap_or(2);
    let parsed: Option<Value> =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).ok();
    let Some(v) = parsed.filter(|_| code != 2 || name == "check") else {
        return Ok(tool_result(
            format!(
                "trackit {name} failed (exit {code}): {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            None,
            true,
        ));
    };
    let v = if name == "scan" {
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
        let findings = v["findings"].as_array().cloned().unwrap_or_default();
        let list: Vec<Value> = findings
            .iter()
            .take(limit)
            .map(|f| {
                let rule = f["rule"].as_str().unwrap_or("");
                json!({
                    "file": f["path"], "line": f["line"], "rule": rule,
                    "severity": f["severity"], "symbol": f["symbol"], "message": f["message"],
                    "hint": crate::rules::hint(rule),
                })
            })
            .collect();
        json!({
            "files": v["files"].as_array().map_or(0, Vec::len),
            "findings_total": findings.len(),
            "findings": list,
            "duplication_percent": v["dup"]["percent"],
        })
    } else {
        v
    };
    Ok(tool_result(v.to_string(), Some(v), code == 2))
}

/// Response to one JSON-RPC message, or None for notifications.
pub fn handle(msg: &Value, exe: &Path) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let id = id?;
    let res: Result<Value, (i64, String)> = match method {
        "initialize" => {
            let asked = msg["params"]["protocolVersion"].as_str().unwrap_or("");
            let v = if PROTOCOLS.contains(&asked) {
                asked
            } else {
                PROTOCOLS[0]
            };
            Ok(json!({
                "protocolVersion": v,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "trackit", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Call check after editing code; fix each new finding at its cause, guided by its hint."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let p = &msg["params"];
            match p["name"].as_str() {
                Some(n) => call(exe, n, p.get("arguments").unwrap_or(&json!({}))),
                None => Err((-32602, "missing tool name".into())),
            }
        }
        "" => Err((-32600, "invalid request".into())),
        m => Err((-32601, format!("method not found: {m}"))),
    };
    Some(match res {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    })
}

/// Serve until `input` closes.
pub fn serve(input: impl BufRead, mut output: impl Write, exe: &Path) -> anyhow::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let r: Vec<Value> = batch.iter().filter_map(|m| handle(m, exe)).collect();
                (!r.is_empty()).then_some(Value::Array(r))
            }
            Ok(m) => handle(&m, exe),
            Err(e) => Some(
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}}),
            ),
        };
        if let Some(r) = reply {
            writeln!(output, "{r}")?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripted_protocol_session() {
        let input = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"nope"}"#,
            "{not json",
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"lint","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#,
        ]
        .join("\n");
        let mut out = Vec::new();
        serve(input.as_bytes(), &mut out, Path::new("/nonexistent")).unwrap();
        let replies: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 6);
        assert_eq!(replies[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(replies[0]["result"]["serverInfo"]["name"], "trackit");
        let names: Vec<&str> = replies[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["check", "scan"]);
        assert_eq!(replies[2]["error"]["code"], -32601);
        assert_eq!(replies[3]["error"]["code"], -32700);
        assert_eq!(replies[4]["error"]["code"], -32602);
        assert_eq!(replies[5]["id"], 5);
    }
}
