//! 账号级「给 WorkBuddy 的指令」存档与回写。
//!
//! WorkBuddy 把界面里的「给 WorkBuddy 的指令」写入数据根下 `app/app-config.json` 的
//! `personalization` 段（`customPrompt` + `toneStyle`）。该文件是设备级单文件，不含
//! 账号标识；切换账号时若不处理，上一个账号写下的指令会在下一个账号继续生效
//! （实测：1322 字符的个人身份指令跨账号串用）。
//!
//! 本模块只搬迁 `personalization` 一个段：`locale`、`disableAgentTeams` 等设备级键
//! 原样保留，避免切号顺带改变语言与功能开关。存档落在
//! `~/.wb-switch/personalization/user-<uid>.json`，与账号库同目录，由本工具独占管理。
//!
//! 语义（design §P）：
//!   1. 切号前把当前登录账号的段存回其存档（[`stash_at`]）；
//!   2. 切号后把目标账号的存档写回配置（[`apply_at`]）；
//!   3. 目标账号没有存档时**移除该段**，绝不继承上一个账号的内容；
//!   4. 配置文件缺失（客户端尚未初始化）时不做任何写入，避免凭空生成文件；
//!   5. 写后读回校验，段值必须与目标一致，否则报错而不是报告成功。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::modules::config::{atomic_write, store_dir};
use crate::modules::variant::WbVariant;

/// 配置文件中承载「给 WorkBuddy 的指令」的顶层键。
pub const SECTION: &str = "personalization";
/// 存档目录名（相对 `~/.wb-switch`）。
pub const PROFILE_DIR: &str = "personalization";
/// uid 安全化后的文件名上限，避免异常 uid 生成超长文件名。
const MAX_STEM_LEN: usize = 128;

/// 当前档位的 `app-config.json` 路径（国内版 `~/.workbuddy`，国际版 `~/.workbuddy-ai`）。
pub fn app_config_path(variant: WbVariant) -> PathBuf {
    app_config_path_at(&variant.data_root())
}

/// [`app_config_path`] 的可测实现：显式传入数据根。
fn app_config_path_at(data_root: &Path) -> PathBuf {
    data_root.join("app").join("app-config.json")
}

/// 账号个性化配置存档目录。
pub fn profiles_dir() -> PathBuf {
    store_dir().join(PROFILE_DIR)
}

/// 某账号的个性化配置存档路径。
pub fn profile_path(uid: &str) -> PathBuf {
    profiles_dir().join(profile_file_name(uid))
}

/// 存档文件名：`user-<uid>.json`，与账号库同目录、一眼可辨归属。
fn profile_file_name(uid: &str) -> String {
    format!("user-{}.json", profile_file_stem(uid))
}

/// [`profiles_dir`] 的可测实现：显式传入工具存储根。
fn profiles_dir_at(store_root: &Path) -> PathBuf {
    store_root.join(PROFILE_DIR)
}

/// uid → 存档文件名（不含扩展名）。
///
/// 只保留文件系统安全字符，其余折叠为 `_`：uid 正常是 UUID，但账号库允许导入任意
/// 平台标识，不能让 `/`、`:` 之类字符决定落盘位置。
pub fn profile_file_stem(uid: &str) -> String {
    let mut out = String::with_capacity(uid.len());
    for ch in uid.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.len() > MAX_STEM_LEN {
        out.truncate(MAX_STEM_LEN);
    }
    out
}

fn require_uid(uid: &str) -> Result<&str, String> {
    let trimmed = uid.trim();
    if trimmed.is_empty() {
        return Err("账号 uid 为空，无法定位个性化配置存档".to_string());
    }
    Ok(trimmed)
}

/// 读 JSON 配置。
///
/// 三态必须分开，不能一律返回 `None`：文件不存在是「客户端尚未初始化」，可以安全跳过；
/// 文件存在但解析失败是「配置损坏」，静默跳过会让人误以为隔离已生效，而实际仍在串号。
fn read_json(path: &Path) -> Result<Option<Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("读取 {} 失败：{error}", path.display())),
    };
    // Windows 侧写入可能带 BOM；空文件按「尚无配置」处理，不当作损坏。
    let trimmed = text.trim_start_matches('\u{feff}');
    if trimmed.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(trimmed)
        .map(Some)
        .map_err(|e| format!("解析 {} 失败：{e}", path.display()))
}

fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建 {} 失败：{e}", parent.display()))?;
    }
    let content = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    atomic_write(path, &content).map_err(|e| e.to_string())
}

/// `customPrompt` 的字符数（只用于日志与报告，绝不输出指令正文）。
fn prompt_chars(section: &Value) -> usize {
    section
        .get("customPrompt")
        .and_then(Value::as_str)
        .map(|s| s.chars().count())
        .unwrap_or(0)
}

/// 把当前配置里的 `personalization` 段存回 `uid` 的存档，返回被存档的段。
///
/// 配置文件不存在（客户端尚未初始化）时返回 `Ok(None)` 且不落盘：不凭空为一个从未
/// 写入过的账号生成存档。段缺失按空对象处理——客户端已清空指令时存档也应随之清空。
pub fn stash_at(config_path: &Path, store_root: &Path, uid: &str) -> Result<Option<Value>, String> {
    let uid = require_uid(uid)?;
    let Some(root) = read_json(config_path)? else {
        return Ok(None);
    };
    if !root.is_object() {
        return Err(format!(
            "{} 根节点不是对象，已跳过个性化配置存档",
            config_path.display()
        ));
    }
    let section = root.get(SECTION).cloned().unwrap_or_else(|| json!({}));
    if !section.is_object() {
        return Err(format!(
            "{} 的 {} 段不是对象，已跳过个性化配置存档",
            config_path.display(),
            SECTION
        ));
    }
    let path = profiles_dir_at(store_root).join(profile_file_name(uid));
    write_json(&path, &section)?;
    Ok(Some(section))
}

/// 回写结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ApplyOutcome {
    /// 目标账号是否存在存档（空对象按「无有效存档」处理）。
    pub has_profile: bool,
    /// 是否移除了配置里的段（无存档时为 true）。
    pub cleared: bool,
    /// 期望写回的段；无存档时为 `Null`。
    pub section: Value,
}

/// 把 `uid` 的存档写回配置文件的 `personalization` 段。
///
/// 目标账号没有存档时移除该段。配置文件不存在且无需写入时返回结果但不创建文件。
pub fn apply_at(config_path: &Path, store_root: &Path, uid: &str) -> Result<ApplyOutcome, String> {
    let uid = require_uid(uid)?;
    let profile = read_json(&profiles_dir_at(store_root).join(profile_file_name(uid)))?;

    let plan = match profile {
        None => None,
        Some(Value::Object(map)) if map.is_empty() => None,
        Some(v @ Value::Object(_)) => Some(v),
        Some(_) => {
            return Err(format!(
                "账号 {uid} 的个性化存档格式非法（非 JSON 对象），已跳过回写"
            ))
        }
    };

    let existing = read_json(config_path)?;
    if matches!(existing.as_ref(), Some(root) if !root.is_object()) {
        return Err(format!(
            "{} 根节点不是对象，已跳过个性化配置回写",
            config_path.display()
        ));
    }

    let (has_profile, cleared, section) = match &plan {
        Some(v) => (true, false, v.clone()),
        None => (false, true, Value::Null),
    };
    let outcome = ApplyOutcome {
        has_profile,
        cleared,
        section: section.clone(),
    };

    // 无存档且配置文件从未存在：不创建文件，等客户端首次启动自行生成。
    let Some(mut root) = existing else {
        return Ok(outcome);
    };
    let current = root.get(SECTION).cloned().unwrap_or(Value::Null);
    if current == section {
        // 已经是目标状态：幂等返回，不做无谓写入。
        return Ok(outcome);
    }

    {
        let obj = root
            .as_object_mut()
            .expect("根节点已在上方校验为对象");
        match &plan {
            Some(v) => {
                obj.insert(SECTION.to_string(), v.clone());
            }
            None => {
                obj.remove(SECTION);
            }
        }
    }
    write_json(config_path, &root)?;

    // 写后读回校验：段值必须与目标一致，避免并发回写或部分写入被当作成功。
    let written = read_json(config_path)?
        .ok_or_else(|| "个性化配置写后读取失败".to_string())?;
    let actual = written.get(SECTION).cloned().unwrap_or(Value::Null);
    if actual != section {
        return Err("个性化配置写后校验失败：读回的段与目标不一致".to_string());
    }
    Ok(outcome)
}

/// 切号时的完整搬迁：先存回源账号，再回写目标账号。
///
/// `from_uid` 缺失（未登录 / 认证文件不存在）时只做回写，不做存档。
/// 源与目标相同时直接跳过，避免把同一份配置来回覆盖。
pub fn swap_at(
    config_path: &Path,
    store_root: &Path,
    from_uid: Option<&str>,
    to_uid: &str,
) -> Result<Value, String> {
    let to_uid = require_uid(to_uid)?;
    let from_uid = from_uid.map(str::trim).filter(|s| !s.is_empty());
    if from_uid == Some(to_uid) {
        return Ok(json!({
            "ok": true,
            "skipped": true,
            "reason": "源账号与目标账号相同",
            "to": to_uid,
        }));
    }

    let stashed = match from_uid {
        Some(uid) => stash_at(config_path, store_root, uid)?,
        None => None,
    };
    let outcome = apply_at(config_path, store_root, to_uid)?;

    Ok(json!({
        "ok": true,
        "from": from_uid,
        "to": to_uid,
        "stashed": stashed.as_ref().map(|section| prompt_chars(section)),
        "applied": !outcome.cleared,
        "cleared": outcome.cleared,
        "customPromptChars": prompt_chars(&outcome.section),
    }))
}

/// 生产入口：按档位定位配置与存档根。
pub fn swap_for_switch(
    variant: WbVariant,
    from_uid: Option<&str>,
    to_uid: &str,
) -> Result<Value, String> {
    swap_at(&app_config_path(variant), &store_dir(), from_uid, to_uid)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "wb_switch_personalization_{}_{name}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn config_path(&self) -> PathBuf {
            app_config_path_at(&self.0.join("data"))
        }

        fn store_root(&self) -> PathBuf {
            self.0.join("store")
        }

        fn write_config(&self, value: Value) {
            write_json(&self.config_path(), &value).unwrap();
        }

        fn read_config(&self) -> Value {
            read_json(&self.config_path()).unwrap().unwrap()
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn account_config(prompt: &str) -> Value {
        json!({
            "disableAgentTeams": false,
            "locale": "zh-CN",
            "personalization": {"customPrompt": prompt, "toneStyle": "professional"}
        })
    }

    /// 回写只替换 personalization，设备级键必须原样保留。
    #[test]
    fn apply_keeps_device_level_keys() {
        let root = TempRoot::new("keep-device-keys");
        root.write_config(account_config("账号 A 的指令"));
        write_json(
            &profiles_dir_at(&root.store_root()).join("user-b.json"),
            &json!({"customPrompt": "账号 B 的指令", "toneStyle": "casual"}),
        )
        .unwrap();

        let outcome = apply_at(&root.config_path(), &root.store_root(), "b").unwrap();
        assert!(outcome.has_profile && !outcome.cleared);

        let written = root.read_config();
        assert_eq!(written["locale"], "zh-CN");
        assert_eq!(written["disableAgentTeams"], false);
        assert_eq!(written["personalization"]["customPrompt"], "账号 B 的指令");
        assert_eq!(written["personalization"]["toneStyle"], "casual");
    }

    /// 目标账号无存档时移除该段：绝不把上一个账号的指令带给下一个账号。
    #[test]
    fn missing_profile_clears_section_instead_of_leaking() {
        let root = TempRoot::new("no-leak");
        root.write_config(account_config("账号 A 的指令"));

        let outcome = apply_at(&root.config_path(), &root.store_root(), "f268bed4").unwrap();
        assert!(!outcome.has_profile && outcome.cleared);

        let written = root.read_config();
        assert!(written.get(SECTION).is_none());
        assert_eq!(written["locale"], "zh-CN");
    }

    /// 存档 → 清空 → 恢复：切回原账号必须还原原指令。
    #[test]
    fn stash_then_restore_round_trip() {
        let root = TempRoot::new("round-trip");
        root.write_config(account_config("账号 A 的指令"));

        let stashed = stash_at(&root.config_path(), &root.store_root(), "a")
            .unwrap()
            .expect("配置文件存在时必须存档");
        assert_eq!(stashed["customPrompt"], "账号 A 的指令");

        apply_at(&root.config_path(), &root.store_root(), "b").unwrap();
        assert!(root.read_config().get(SECTION).is_none());

        apply_at(&root.config_path(), &root.store_root(), "a").unwrap();
        assert_eq!(
            root.read_config()["personalization"]["customPrompt"],
            "账号 A 的指令"
        );
    }

    /// 配置文件从未存在时不得凭空创建。
    #[test]
    fn missing_config_is_not_created() {
        let root = TempRoot::new("no-create");
        let outcome = apply_at(&root.config_path(), &root.store_root(), "b").unwrap();
        assert!(outcome.cleared);
        assert!(!root.config_path().exists());
        assert!(stash_at(&root.config_path(), &root.store_root(), "a")
            .unwrap()
            .is_none());
    }

    /// 重复回写幂等：段已是目标值时不做无谓写入。
    #[test]
    fn apply_is_idempotent() {
        let root = TempRoot::new("idempotent");
        root.write_config(account_config("账号 A 的指令"));
        write_json(
            &profiles_dir_at(&root.store_root()).join("user-a.json"),
            &json!({"customPrompt": "账号 A 的指令", "toneStyle": "professional"}),
        )
        .unwrap();

        let first = apply_at(&root.config_path(), &root.store_root(), "a").unwrap();
        let second = apply_at(&root.config_path(), &root.store_root(), "a").unwrap();
        assert_eq!(first, second);
        assert_eq!(
            root.read_config()["personalization"]["customPrompt"],
            "账号 A 的指令"
        );
    }

    /// 空 uid 必须拒绝：不猜账号，也不落到公共文件名。
    #[test]
    fn empty_uid_is_rejected() {
        let root = TempRoot::new("empty-uid");
        root.write_config(account_config("账号 A 的指令"));
        assert!(apply_at(&root.config_path(), &root.store_root(), "   ").is_err());
        assert!(stash_at(&root.config_path(), &root.store_root(), "").is_err());
    }

    /// uid 含路径字符时折叠为安全文件名，不得逃出存档目录。
    #[test]
    fn profile_stem_is_filesystem_safe() {
        assert_eq!(profile_file_stem("a/b:c*d"), "a_b_c_d");
        assert_eq!(profile_file_stem(" .. "), "..");
        assert_eq!(
            profile_file_stem("8bc43b9b-611b-4c59-ae90-d86969619da2"),
            "8bc43b9b-611b-4c59-ae90-d86969619da2"
        );
        assert!(profile_file_stem(&"x".repeat(200)).len() <= MAX_STEM_LEN);
        let path = profile_path("../../etc/passwd");
        assert!(
            path.starts_with(profiles_dir()),
            "存档路径必须留在存档目录内：{}",
            path.display()
        );
    }

    /// 存档不是对象时明确报错，不静默写坏配置。
    #[test]
    fn non_object_profile_is_rejected() {
        let root = TempRoot::new("bad-profile");
        root.write_config(account_config("账号 A 的指令"));
        write_json(
            &profiles_dir_at(&root.store_root()).join("user-x.json"),
            &json!("不是对象"),
        )
        .unwrap();
        assert!(apply_at(&root.config_path(), &root.store_root(), "x").is_err());
        assert_eq!(
            root.read_config()["personalization"]["customPrompt"],
            "账号 A 的指令"
        );
    }

    /// 源与目标相同时跳过，且不改动配置。
    #[test]
    fn same_account_swap_is_skipped() {
        let root = TempRoot::new("same-account");
        root.write_config(account_config("账号 A 的指令"));
        let report = swap_at(
            &root.config_path(),
            &root.store_root(),
            Some("a"),
            "a",
        )
        .unwrap();
        assert_eq!(report["skipped"], true);
        assert_eq!(
            root.read_config()["personalization"]["customPrompt"],
            "账号 A 的指令"
        );
    }

    /// 完整搬迁报告：源账号被存档，目标账号被回写，且不输出指令正文。
    #[test]
    fn swap_reports_without_leaking_prompt_text() {
        let root = TempRoot::new("swap-report");
        root.write_config(account_config("账号 A 的指令"));
        write_json(
            &profiles_dir_at(&root.store_root()).join("user-b.json"),
            &json!({"customPrompt": "账号 B 的指令"}),
        )
        .unwrap();

        let report = swap_at(
            &root.config_path(),
            &root.store_root(),
            Some("a"),
            "b",
        )
        .unwrap();
        assert_eq!(report["ok"], true);
        assert_eq!(report["from"], "a");
        assert_eq!(report["to"], "b");
        assert_eq!(report["applied"], true);
        assert_eq!(report["stashed"], "账号 A 的指令".chars().count());
        assert!(!report.to_string().contains("账号 A 的指令"));
        assert_eq!(
            root.read_config()["personalization"]["customPrompt"],
            "账号 B 的指令"
        );
    }
}
