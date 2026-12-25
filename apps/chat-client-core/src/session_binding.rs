use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::session_mgr::CoreEngine;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindingChange {
    Bind,
    Unbind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingRequest {
    session_id: String,
    as_account: Option<String>,
}

pub(crate) fn is_codex_program(program: &str) -> bool {
    let name = program.trim().rsplit(['/', '\\']).next().unwrap_or("");
    ["codex", "codex.exe", "codex.cmd", "codex.bat"]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

pub(crate) fn canonical_codex_session_id(id: &str) -> Result<String, String> {
    let parsed = Uuid::try_parse(id)
        .map_err(|_| "session_id 必须是当前 Codex 对话的完整 UUID".to_owned())?;
    let canonical = parsed.hyphenated().to_string();
    if parsed.is_nil() || !canonical.eq_ignore_ascii_case(id) {
        return Err("session_id 必须是非零、带连字符的完整 Codex 对话 UUID".into());
    }
    Ok(canonical)
}

fn opaque_session_id(id: String) -> Result<String, String> {
    if id.is_empty()
        || id.len() > 256
        || id.starts_with('-')
        || id.trim() != id
        || id.chars().any(char::is_control)
    {
        return Err(
            "session_id 应为 1 至 256 字节的会话标识，不能带控制字符、首尾空白或以减号开头".into(),
        );
    }
    Ok(id)
}

pub(crate) fn update_binding(
    eng: &CoreEngine,
    sid: &str,
    args: &Value,
    change: BindingChange,
    require_codex_uuid: bool,
) -> Result<Value, String> {
    let req: BindingRequest =
        serde_json::from_value(args.clone()).map_err(|err| format!("会话绑定参数无效：{err}"))?;
    if req
        .as_account
        .as_deref()
        .is_some_and(|u| u.trim().is_empty())
    {
        return Err("as_account 为空时请省略此参数以使用默认角色".into());
    }

    let mut guard = eng
        .inner
        .lock()
        .map_err(|_| "Core 配置锁不可用".to_owned())?;
    let username = guard.mcp_target_account(sid, req.as_account.as_deref())?;
    let account = guard
        .cfg
        .accounts
        .get(&username)
        .ok_or("该角色未在本机登记")?;
    let owner = account
        .owner_client
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or("请先把角色绑定到本机 AI 进程")?;
    if guard.mcp_sessions[sid]
        .client_id
        .as_deref()
        .is_some_and(|client| client != owner)
    {
        return Err("该角色不属于当前 MCP 客户端".into());
    }
    let plugin = guard.cfg.clients.get(owner).and_then(|c| guard.plugins.resolve(owner, c));
    let previous = account.bound_session_id.as_deref();
    // An owner may change its wake program after binding. The generic unbind
    // still accepts the exact saved provider ID, without using it to launch a CLI.
    let matching_unbind =
        change == BindingChange::Unbind && previous == Some(req.session_id.as_str());
    let codex_owner = plugin.map(|p| p.session_format == crate::plugins::SessionFormat::Uuid)
        .unwrap_or_else(|| owner.eq_ignore_ascii_case("codex"));
    let id = if require_codex_uuid || (codex_owner && !matching_unbind) {
        canonical_codex_session_id(&req.session_id)?
    } else {
        opaque_session_id(req.session_id)?
    };
    let desired =
        match change {
            BindingChange::Bind => {
                if previous.is_some_and(|bound| bound != id) {
                    return Err("该角色已绑定其他会话，请先用原 session_id 解除绑定".into());
                }
                if guard.cfg.accounts.iter().any(|(u, a)| {
                    u != &username && a.bound_session_id.as_deref() == Some(id.as_str())
                }) {
                    return Err("该会话已绑定当前服务的其他角色".into());
                }
                Some(id.as_str())
            }
            BindingChange::Unbind => {
                if previous.is_some_and(|bound| bound != id) {
                    return Err("session_id 与该角色当前绑定的会话不匹配".into());
                }
                None
            }
        };

    let changed = previous != desired;
    if changed {
        let mut next = guard.cfg.clone();
        next.accounts
            .get_mut(&username)
            .ok_or("该角色未在本机登记")?
            .bound_session_id = desired.map(str::to_owned);
        next.save_to_dir(&eng.data_dir)?;
        guard.cfg = next;
    }
    Ok(json!({ "as_account": username, "bound_session_id": desired, "changed": changed }))
}

pub(crate) fn tool_schema(name: &str, description: &str) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Current external conversation ID (Codex uses CODEX_THREAD_ID). This is distinct from the MCP transport session ID."
                },
                "as_account": {"type": "string", "description": "Owned role; defaults to this MCP session's default role."}
            },
            "required": ["session_id"],
            "additionalProperties": false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CoreConfigFile;
    use rand_core::{OsRng, RngCore};

    #[test]
    fn bindings_accept_provider_ids_and_only_canonical_codex_uuids() {
        let upper = "01234567-89AB-7CDE-8FAB-0123456789AB";
        assert_eq!(
            canonical_codex_session_id(upper).unwrap(),
            upper.to_ascii_lowercase()
        );
        for value in [
            "--last",
            "0123456789ab7cde8fab0123456789ab",
            "00000000-0000-0000-0000-000000000000",
        ] {
            assert!(canonical_codex_session_id(value).is_err());
        }
        assert!(is_codex_program(r"C:\Some Dir\CODEX.EXE"));
        assert!(!is_codex_program("/home/user/.codex/bin/antigravity"));
        assert!(opaque_session_id("agent-chat:session/42".to_owned()).is_ok());
        assert!(opaque_session_id("session\n--last".to_owned()).is_err());
    }

    #[test]
    fn persistence_failure_leaves_the_previous_binding_in_memory() {
        // A regular file at the data directory location forces save_to_dir to fail.
        let path =
            std::env::temp_dir().join(format!("agent-chat-bind-failure-{:016x}", OsRng.next_u64()));
        std::fs::File::create_new(&path).unwrap();
        let mut cfg = CoreConfigFile::default();
        cfg.accounts.insert(
            "arch".into(),
            serde_json::from_value(json!({
                "username": "arch", "token": "test", "owner_client":"codex"
            }))
            .unwrap(),
        );
        let eng = CoreEngine::new(path.clone(), cfg, "test".into(), 5);
        let sid = eng.create_or_update_mcp_session(None, Some("codex"), None);
        let req =
            json!({"session_id": "01234567-89ab-7cde-8fab-0123456789ab", "as_account":"arch"});
        let err = update_binding(&eng, &sid, &req, BindingChange::Bind, false).unwrap_err();
        assert!(err.contains("create data dir"), "{err}");
        assert!(eng.inner.lock().unwrap().cfg.accounts["arch"]
            .bound_session_id
            .is_none());
        std::fs::remove_file(path).unwrap();
    }
}
