//! 架空の設定と指定URLで、自動振り分けとローカル安全判定を確認する。
use anyhow::{Context, ensure};
use http_selector::{
    association::StoredRule,
    model::{DefaultRule, Profile},
    risk::{inspect_approved, normalize_approved_domains},
    session::resolve_route,
    url_input::ValidatedUrl,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    #[serde(default = "enabled")]
    interruption_enabled: bool,
    #[serde(default)]
    approved_domains: Vec<String>,
    profiles: Vec<ProfileInput>,
    #[serde(default)]
    rules: Vec<RuleInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileInput {
    id: i64,
    browser: String,
    name: String,
    #[serde(default)]
    favorite: bool,
    #[serde(default = "enabled")]
    enabled: bool,
    #[serde(default = "enabled")]
    available: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleInput {
    profile_id: i64,
    pattern: String,
    #[serde(default = "enabled")]
    enabled: bool,
}

fn enabled() -> bool {
    true
}

fn inspect(input: &str, url: &ValidatedUrl) -> anyhow::Result<Value> {
    let fixture: Fixture = serde_json::from_str(input).context("隔離設定のJSONを読み取れません")?;
    let mut ids = HashSet::new();
    let mut profiles = Vec::new();
    for item in fixture.profiles {
        ensure!(
            item.id > 0 && ids.insert(item.id),
            "プロファイルIDは重複のない正の整数で指定してください"
        );
        profiles.push(Profile {
            id: item.id,
            browser_type: item.browser.parse()?,
            profile_id: item.id.to_string(),
            detected_name: item.name,
            alias_name: String::new(),
            comment: String::new(),
            sort_order: profiles.len() as i64,
            favorite: item.favorite,
            enabled: item.enabled,
            available: item.available,
            icon_path: None,
            created_at: 0,
            updated_at: 0,
        });
    }
    let mut rules = Vec::new();
    for (index, item) in fixture.rules.into_iter().enumerate() {
        let id = index as i64 + 1;
        ensure!(
            ids.contains(&item.profile_id) && !item.pattern.trim().is_empty(),
            "ルール{id}に未定義のプロファイルIDか空の条件が指定されています"
        );
        StoredRule::decode(&item.pattern).with_context(|| format!("ルール{id}の条件が不正です"))?;
        rules.push(DefaultRule {
            id,
            profile_id: item.profile_id,
            pattern: item.pattern,
            enabled: item.enabled,
            sort_order: index as i64,
            created_at: 0,
            updated_at: 0,
        });
    }
    let report = inspect_approved(url, &normalize_approved_domains(&fixture.approved_domains)?);
    let route = resolve_route(&profiles, &rules, url, fixture.interruption_enabled);
    let routing = match route {
        Some(route) => json!({
            "kind": if route.rule_id.is_some() { "rule" } else { "favorite" },
            "rule_id": route.rule_id,
            "profile": {
                "id": route.profile.id,
                "browser": route.profile.browser_type.display_name(),
                "name": route.profile.display_name()
            }
        }),
        None => json!({ "kind": "manual", "rule_id": null, "profile": null }),
    };
    Ok(json!({
        "risk": {
            "host": report.host,
            "original_host": report.original_host,
            "requires_confirmation": report.requires_confirmation(),
            "reasons": report.reasons,
            "approvable_domains": report.approvable_domains,
        },
        "routing": routing,
    }))
}

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (settings, address, shift) = match args.as_slice() {
        [settings, address] => (settings, address, false),
        [settings, address, flag] if flag == "--shift" => (settings, address, true),
        _ => anyhow::bail!("使用法: cargo run --example inspect_url -- <設定JSON> <URL> [--shift]"),
    };
    let url = ValidatedUrl::parse(
        address
            .to_str()
            .context("URLを文字列として読み取れません")?,
    )?
    .with_forced_confirmation(shift);
    let input = std::fs::read_to_string(Path::new(settings)).context("隔離設定を読み取れません")?;
    let result = inspect(&input, &url)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("inspect_url.sample.json");

    #[test]
    fn rule_favorite_and_shift_share_product_routing() -> anyhow::Result<()> {
        let url = ValidatedUrl::parse("https://example.com/work/a?tenant=demo")?;
        let result = inspect(EXAMPLE, &url)?;
        assert_eq!(result["routing"]["kind"], "rule");
        assert_eq!(result["routing"]["rule_id"], 2);
        assert_eq!(result["routing"]["profile"]["browser"], "Microsoft Edge");
        assert_eq!(result["routing"]["profile"]["name"], "仕事用");

        let miss = ValidatedUrl::parse("https://example.org/")?;
        let fallback = inspect(EXAMPLE, &miss)?;
        assert_eq!(fallback["routing"]["kind"], "favorite");
        assert!(fallback["routing"]["rule_id"].is_null());
        assert_eq!(fallback["routing"]["profile"]["browser"], "Google Chrome");
        assert_eq!(
            inspect(EXAMPLE, &url.with_forced_confirmation(true))?["routing"]["kind"],
            "manual"
        );
        Ok(())
    }

    #[test]
    fn warning_is_reported_independently_of_routing_and_honors_approval() -> anyhow::Result<()> {
        let url = ValidatedUrl::parse("https://microsfot.com/?token=example-private-marker")?;
        let warned = inspect(EXAMPLE, &url)?;
        assert_eq!(warned["routing"]["kind"], "favorite");
        assert_eq!(warned["risk"]["requires_confirmation"], true);
        assert!(!warned["risk"]["reasons"].as_array().unwrap().is_empty());
        assert!(!warned.to_string().contains("example-private-marker"));

        let mut approved: Value = serde_json::from_str(EXAMPLE)?;
        approved["approved_domains"] = json!(["MICROSFOT.COM."]);
        assert_eq!(
            inspect(&approved.to_string(), &url)?["risk"]["requires_confirmation"],
            false
        );
        Ok(())
    }

    #[test]
    fn invalid_url_and_invalid_fixture_fail() -> anyhow::Result<()> {
        assert!(ValidatedUrl::parse("file:///C:/test").is_err());
        let mut fixture: Value = serde_json::from_str(EXAMPLE)?;
        fixture["rules"][0]["profile_id"] = json!(999);
        assert!(
            inspect(
                &fixture.to_string(),
                &ValidatedUrl::parse("https://example.com/")?
            )
            .is_err()
        );
        Ok(())
    }
}
