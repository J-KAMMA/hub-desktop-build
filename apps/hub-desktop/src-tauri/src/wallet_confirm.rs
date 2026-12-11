//! ソラナ・ビットコインの送金が必ず通る確認の口。
//! どの送金も、既存のネイティブ確認ダイアログ（desktop_wallet::request_confirmation）に
//! ネットワーク・宛先・金額・手数料と（本番網なら）「本物のお金が動きます」を出し、承認されたときだけ署名する。
//! 自動承認の予算（auto-approve）と AI エージェントの購入の道は、ここにも送金関数にも届かない。
//! それを守る検査が末尾の試験（ソースを走査する）。

#[allow(async_fn_in_trait)]
pub trait Confirm: Sync {
    async fn confirm(&self, summary: &str, detail: &str) -> Result<bool, String>;
}

/// 本番の確認。ネイティブの OS ダイアログ。窓からは答えられない。
/// Unicode の書式文字（Cf）。向きを変える文字やゼロ幅文字は、窓の表示と署名する中身を食い違わせる。
pub fn is_format_char(c: char) -> bool {
    matches!(u32::from(c),
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x8E2 | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064
        | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A
        | 0xE0001 | 0xE0020..=0xE007F)
}

pub struct NativeDialog<'a>(pub &'a tauri::AppHandle);

impl Confirm for NativeDialog<'_> {
    async fn confirm(&self, summary: &str, detail: &str) -> Result<bool, String> {
        crate::desktop_wallet::request_confirmation(self.0, summary, detail).await
    }
}

/// 確認ダイアログの文。順序は ネットワーク、宛先、金額、手数料、本物のお金の注意、その他。
pub fn dialog_text(summary: &str, network: &str, mainnet: bool, to: &str, amount: &str, fee: &str, extra: &[String]) -> (String, String) {
    let mut lines = vec![
        format!("ネットワーク: {network}"),
        format!("宛先: {to}"),
        format!("金額: {amount}"),
        format!("手数料: {fee}"),
    ];
    if mainnet { lines.push("本物のお金が動きます".to_owned()); }
    lines.extend(extra.iter().cloned());
    (summary.to_owned(), lines.join("\n"))
}

#[cfg(test)]
pub struct Answer(pub bool, pub std::sync::Mutex<Vec<(String, String)>>);

#[cfg(test)]
impl Answer {
    pub fn yes() -> Self { Answer(true, std::sync::Mutex::new(Vec::new())) }
    pub fn no() -> Self { Answer(false, std::sync::Mutex::new(Vec::new())) }
    pub fn asked(&self) -> usize { self.1.lock().unwrap().len() }
}

#[cfg(test)]
impl Confirm for Answer {
    async fn confirm(&self, summary: &str, detail: &str) -> Result<bool, String> {
        self.1.lock().unwrap().push((summary.to_owned(), detail.to_owned()));
        Ok(self.0)
    }
}

#[cfg(test)]
mod wallet_confirm_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn wallet_dialog_order_and_mainnet_warning() {
        let (_, detail) = dialog_text("送る", "Bitcoin", true, "bc1qexample", "0.001 BTC", "154 sat", &["おつり: あり".to_owned()]);
        let lines: Vec<&str> = detail.lines().collect();
        assert_eq!(&lines[..5], ["ネットワーク: Bitcoin", "宛先: bc1qexample", "金額: 0.001 BTC", "手数料: 154 sat", "本物のお金が動きます"]);
        assert_eq!(lines[5], "おつり: あり");
        let (_, test_detail) = dialog_text("送る", "Bitcoin signet", false, "tb1q", "1 BTC", "1 sat", &[]);
        assert!(!test_detail.contains("本物のお金"));
    }

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() { rust_files(&path, out); } else if path.extension().is_some_and(|e| e == "rs") { out.push(path); }
        }
    }

    fn src_files() -> Vec<(String, String)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&root, &mut files);
        files.into_iter().map(|p| {
            let name = p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            let text = std::fs::read_to_string(&p).unwrap();
            (name, text)
        }).collect()
    }

    /// 自動承認の予算と AI エージェントの購入の道が、ソラナ・ビットコインの送金へ届かないことを固定する。
    /// 送金関数は lib.rs の薄い包みからだけ呼ばれ、ほかのどの源ファイルも触れない。
    #[test]
    fn wallet_sol_btc_sends_never_reachable_from_auto_approve_or_agent_paths() {
        // 許すのは、ウォレットの部品そのものと、審査の試験だけ。lib.rs は命令の包み。
        let own = ["wallet_seed.rs", "wallet_net.rs", "wallet_confirm.rs", "wallet_sol.rs", "wallet_btc.rs", "wallet_coin.rs", "wallet_tron.rs", "wallet_xrp.rs", "wallet_xlm.rs", "wallet_ton.rs", "wallet_atom.rs", "wallet_near.rs", "wallet_aptos.rs", "wallet_review_tests.rs", "wallet_transfer.rs", "wallet_transfer_tests.rs", "purchase_sbt.rs", "purchase_sbt_tests.rs", "purchase_checkout.rs", "purchase_checkout_tests.rs"];
        let files = src_files();
        assert!(files.iter().any(|(n, _)| n == "desktop_wallet.rs") && files.iter().any(|(n, _)| n == "agent_shop.rs"), "走査の対象が見つからない");
        // `::` の有無や `use crate::{… as …}` の別名では逃げられないよう、名前そのものを探す。
        let needles = ["wallet_sol", "wallet_btc", "wallet_coin", "wallet_tron", "wallet_xrp", "wallet_xlm", "wallet_ton", "wallet_atom", "wallet_near", "wallet_aptos", "wallet_seed", "wallet_confirm::", "wallet_net::", "purchase_sbt"];
        for (name, text) in &files {
            if own.contains(&name.as_str()) || name == "lib.rs" { continue; }
            // ai_wallet.rs（所有者決定 2026-12-08）は seed を持たず、EVM 専用の口 wallet_seed::ai_account() 1つと誤りコードの文字列だけを許す。
            let scrubbed;
            let text = if name == "ai_wallet.rs" { scrubbed = text.replace("wallet_seed::ai_account()", "").replace("wallet_seed_missing", ""); &scrubbed } else { text };
            for needle in needles {
                assert!(!text.contains(needle), "{name} が {needle} に触れている：自動承認・エージェント購入の道は ソラナ/ビットコイン の送金に届いてはいけない");
            }
        }
        // 逆向き: この4つの源が自動承認と購入の道を使わない。
        let forbidden = ["try_auto_approved_typed", "auto_approve_question", "auto_approve_set", "agent_purchases_enabled",
            "send_agent_purchase", "agent_shop", "agent_market_pay", "run_budget", "record_payment_signature"];
        for (name, text) in &files {
            if !["purchase_sbt.rs", "purchase_checkout.rs", "wallet_seed.rs", "wallet_net.rs", "wallet_sol.rs", "wallet_btc.rs", "wallet_coin.rs", "wallet_tron.rs", "wallet_xrp.rs", "wallet_xlm.rs", "wallet_ton.rs", "wallet_atom.rs", "wallet_near.rs", "wallet_aptos.rs"].contains(&name.as_str()) { continue; }
            let production = text.split("#[cfg(test)]").next().unwrap();
            for needle in forbidden {
                assert!(!production.contains(needle), "{name} が {needle} を使っている");
            }
        }
        // 送金関数は確認の口（Confirm）を引数に取り、署名の関数は公開しない。
        for name in ["wallet_sol.rs", "wallet_btc.rs", "wallet_coin.rs", "wallet_tron.rs", "wallet_xrp.rs", "wallet_xlm.rs", "wallet_ton.rs", "wallet_atom.rs", "wallet_near.rs", "wallet_aptos.rs"] {
            let text = &files.iter().find(|(n, _)| n == name).unwrap().1;
            let production = text.split("#[cfg(test)]").next().unwrap();
            assert!(!production.contains("pub fn sign") && !production.contains("pub(crate) fn sign") && !production.contains("pub async fn sign"), "{name} の署名関数が公開されている");
            assert!(production.contains("confirm.confirm("), "{name} の送金が確認の口を通っていない");
        }
        // 購入の証（SBT）の明かす口も、確認の口と同じ守り: 公開の署名関数が無く、確認を通し、命令の登録は lib.rs の3行だけ。
        let sbt = &files.iter().find(|(n, _)| n == "purchase_sbt.rs").unwrap().1;
        let sbt_production = sbt.split("#[cfg(test)]").next().unwrap();
        assert!(!sbt_production.contains("pub fn sign") && !sbt_production.contains("pub(crate) fn sign"), "purchase_sbt の署名関数が公開されている");
        assert!(sbt_production.contains("confirm.confirm("), "purchase_sbt の明かす口が確認を通っていない");
        assert_eq!(sbt_production.matches("sign_digest(").count(), 2, "署名は reveal の1か所だけ（定義と呼び出し）");
        // lib.rs は送金関数の呼び出しを1か所ずつだけ持つ（命令の包み）。
        let lib = &files.iter().find(|(n, _)| n == "lib.rs").unwrap().1;
        assert_eq!(lib.matches("wallet_sol::send(").count(), 1);
        assert_eq!(lib.matches("wallet_btc::send(").count(), 1);
        assert_eq!(lib.matches("wallet_btc::bump(").count(), 1);
        assert_eq!(lib.matches("wallet_coin::send(").count(), 1);
        assert_eq!(lib.matches("wallet_tron::send(").count(), 1);
        assert_eq!(lib.matches("wallet_xrp::send(").count(), 1);
        assert_eq!(lib.matches("wallet_xlm::send(").count(), 1);
        assert_eq!(lib.matches("wallet_ton::send(").count(), 1);
        assert_eq!(lib.matches("wallet_atom::send(").count(), 1);
        assert_eq!(lib.matches("wallet_near::send(").count(), 1);
        assert_eq!(lib.matches("wallet_aptos::send(").count(), 1);
        assert_eq!(lib.matches("mod purchase_sbt;").count(), 1);
        assert_eq!(lib.matches("purchase_sbt::").count(), 3, "命令3つの登録だけ");
    }
}
