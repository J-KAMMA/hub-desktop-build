//! Compile-time feature flags the window may read (never write).
//!
//! DEX (RealDEX swap and bridge) is development-only (2026-12-12, owner decision): the Cargo feature `dex` is off by
//! default, and public releases are built without it. Without it `realdex_fetch` is not compiled and not registered, the
//! RealDEX host list is not embedded, and the window learns that from `desktop_features`, so it renders no swap entry.

use serde::Serialize;

/// Commands that exist only in a `dex` build. The name is compiled only with the feature, so a public binary does not even
/// contain the string (`scripts/release-gate-dex.mjs` looks for it).
#[cfg(feature = "dex")]
pub const DEX_COMMANDS: &[&str] = &["realdex_fetch"];

/// The DEX commands this build registers: all of `DEX_COMMANDS` with the feature, none without it.
pub fn registered_dex_commands() -> &'static [&'static str] {
    #[cfg(feature = "dex")]
    {
        DEX_COMMANDS
    }
    #[cfg(not(feature = "dex"))]
    {
        &[]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Features {
    pub dex: bool,
}

pub fn features() -> Features {
    Features { dex: cfg!(feature = "dex") }
}

#[tauri::command]
pub fn desktop_features() -> Features {
    features()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIB_RS: &str = include_str!("lib.rs");
    /// The names the gate must cover, whether or not this build has them.
    const DEX_COMMAND_NAMES: &[&str] = &["realdex_fetch"];

    #[test]
    fn features_follow_the_cargo_feature() {
        assert_eq!(features().dex, cfg!(feature = "dex"));
        assert_eq!(serde_json::to_value(features()).unwrap(), serde_json::json!({ "dex": cfg!(feature = "dex") }));
    }

    #[test]
    fn dex_commands_are_registered_only_with_the_feature() {
        if cfg!(feature = "dex") {
            assert_eq!(registered_dex_commands(), DEX_COMMAND_NAMES);
        } else {
            assert!(registered_dex_commands().is_empty(), "a build without `dex` must not register a DEX command");
        }
    }

    /// The handler list is a macro, so it cannot be listed at run time. Pin the source instead: every DEX command and its
    /// module are gated by the very cfg that `desktop_features` reports, so the two cannot disagree.
    #[test]
    fn lib_gates_every_dex_command_and_module_behind_the_feature() {
        for name in DEX_COMMAND_NAMES {
            let module = format!("{name}::{name},");
            let at = LIB_RS.find(&module).unwrap_or_else(|| panic!("{module} is not registered in lib.rs"));
            let before = LIB_RS[..at].trim_end();
            assert!(before.ends_with("#[cfg(feature = \"dex\")]"), "{name} must be registered under #[cfg(feature = \"dex\")]");
            assert_eq!(LIB_RS.matches(&module).count(), 1, "{name} is registered more than once");
            let decl = format!("mod {name};");
            let at = LIB_RS.find(&decl).unwrap_or_else(|| panic!("{decl} is missing"));
            assert!(LIB_RS[..at].trim_end().ends_with("#[cfg(feature = \"dex\")]"), "mod {name} must be gated");
        }
    }

    /// The RealDEX host list may be embedded only behind the feature.
    #[test]
    fn the_host_list_is_embedded_only_behind_the_feature() {
        let sources: &[(&str, &str)] = &[
            ("realdex_fetch.rs", include_str!("realdex_fetch.rs")),
            ("agent_chain_check.rs", include_str!("agent_chain_check.rs")),
        ];
        for (file, text) in sources {
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if line.contains("include_str!(\"../../ui/realdex-hosts.json\")") && !line.trim_start().starts_with("//") {
                    let gated = *file == "realdex_fetch.rs" // the whole module is behind `#[cfg(feature = "dex")]` in lib.rs
                        || (i > 0 && lines[i - 1].trim() == "#[cfg(feature = \"dex\")]");
                    assert!(gated, "{file}:{} embeds the RealDEX host list without the feature gate", i + 1);
                }
            }
        }
    }
}
