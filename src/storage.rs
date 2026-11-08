use crate::model::{
    BrowserType, DefaultRule, DetectedProfile, MAX_FAVORITE_PROFILES, MAX_NORMAL_PROFILES, Profile,
};
use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Storage {
    database_path: PathBuf,
}

/// 入れ子条件を知らない旧版が外側ホストだけで自動起動しないように上げた版。
const SCHEMA_VERSION: i64 = 5;
const SETTING_INITIAL_SCAN_COMPLETED: &str = "initial_scan_completed";
const SETTING_RECORD_URL_HISTORY: &str = "record_url_history";
const SETTING_ESCAPE_HOLD_DURATION_TENTHS: &str = "escape_hold_duration_tenths";
const SETTING_OPEN_PROFILE_ON_DOUBLE_CLICK: &str = "open_profile_on_double_click";
const SETTING_INTERRUPTION_ENABLED: &str = "interruption_enabled";
const SETTING_QUAD9_ENABLED: &str = "quad9_enabled";
const SETTING_RISK_APPROVED_DOMAINS: &str = "risk_approved_domains";
pub const DEFAULT_ESCAPE_HOLD_DURATION_TENTHS: u32 = 0;
pub const MIN_ESCAPE_HOLD_DURATION_TENTHS: u32 = 0;
pub const MAX_ESCAPE_HOLD_DURATION_TENTHS: u32 = 100;
pub const DEFAULT_OPEN_PROFILE_ON_DOUBLE_CLICK: bool = true;

fn escape_hold_duration_in_range(tenths: u32) -> bool {
    (MIN_ESCAPE_HOLD_DURATION_TENTHS..=MAX_ESCAPE_HOLD_DURATION_TENTHS).contains(&tenths)
}

impl Storage {
    pub fn new(database_path: impl Into<PathBuf>) -> Self {
        Self {
            database_path: database_path.into(),
        }
    }

    pub fn database_path(&self) -> &Path {
        &self.database_path
    }

    pub fn initialize(&self) -> anyhow::Result<()> {
        let mut connection = self.open()?;
        let version = schema_version(&connection)?;
        anyhow::ensure!(
            version <= SCHEMA_VERSION,
            "新しい版の設定DBはこの版では開けません"
        );
        connection.pragma_update(None, "journal_mode", "DELETE")?;
        let transaction = connection.transaction()?;
        transaction.execute_batch(
            "CREATE TABLE IF NOT EXISTS Profiles (
                 Id INTEGER PRIMARY KEY AUTOINCREMENT,
                 BrowserType INTEGER NOT NULL,
                 ProfileId TEXT NOT NULL,
                 DetectedName TEXT NOT NULL,
                 AliasName TEXT NOT NULL DEFAULT '',
                 Comment TEXT NOT NULL DEFAULT '',
                 SortOrder INTEGER NOT NULL DEFAULT 0,
                 Favorite INTEGER NOT NULL DEFAULT 0,
                 Enabled INTEGER NOT NULL DEFAULT 1,
                 Available INTEGER NOT NULL DEFAULT 1,
                 IconPath TEXT,
                 CreatedAt INTEGER NOT NULL,
                 UpdatedAt INTEGER NOT NULL,
                 UNIQUE(BrowserType, ProfileId)
             );
             CREATE TABLE IF NOT EXISTS Settings (
                 Key TEXT PRIMARY KEY,
                 Value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS UrlHistory (
                 Id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ProfileId INTEGER NOT NULL REFERENCES Profiles(Id) ON DELETE CASCADE,
                 Url TEXT NOT NULL,
                  OpenedAt INTEGER NOT NULL
              );
              CREATE TABLE IF NOT EXISTS DefaultRules (
                  Id INTEGER PRIMARY KEY AUTOINCREMENT,
                  ProfileId INTEGER NOT NULL REFERENCES Profiles(Id) ON DELETE CASCADE,
                  Pattern TEXT NOT NULL,
                  Enabled INTEGER NOT NULL DEFAULT 1,
                  SortOrder INTEGER NOT NULL DEFAULT 0,
                  CreatedAt INTEGER NOT NULL,
                  UpdatedAt INTEGER NOT NULL
              );
             ",
        )?;
        if version < 4 {
            transaction.execute_batch(
                "CREATE TABLE DefaultRulesV4 (
                    Id INTEGER PRIMARY KEY AUTOINCREMENT,
                    ProfileId INTEGER REFERENCES Profiles(Id) ON DELETE CASCADE,
                    Pattern TEXT NOT NULL,
                    Enabled INTEGER NOT NULL DEFAULT 1,
                    SortOrder INTEGER NOT NULL DEFAULT 0,
                    CreatedAt INTEGER NOT NULL,
                    UpdatedAt INTEGER NOT NULL
                 );
                 INSERT INTO DefaultRulesV4 SELECT * FROM DefaultRules;
                 DROP TABLE DefaultRules;
                 ALTER TABLE DefaultRulesV4 RENAME TO DefaultRules;",
            )?;
        }
        transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn schema_needs_migration(&self) -> anyhow::Result<bool> {
        Ok(schema_version(&self.open()?)? < SCHEMA_VERSION)
    }

    pub fn profile_count(&self) -> anyhow::Result<i64> {
        let connection = self.open()?;
        Ok(connection.query_row("SELECT COUNT(*) FROM Profiles", [], |row| row.get(0))?)
    }

    pub fn sync_detected(&self, detected: &[DetectedProfile]) -> anyhow::Result<()> {
        let mut connection = self.open()?;
        let transaction = connection.transaction()?;
        transaction.execute("UPDATE Profiles SET Available = 0", [])?;
        let now = unix_timestamp();
        let next_sort: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(SortOrder), -1) + 1 FROM Profiles",
            [],
            |row| row.get(0),
        )?;
        let mut added = 0_i64;
        for profile in detected {
            let existing_id: Option<i64> = transaction
                .query_row(
                    "SELECT Id FROM Profiles WHERE BrowserType=?1 AND ProfileId=?2",
                    params![profile.browser_type as i64, profile.profile_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id) = existing_id {
                transaction.execute(
                    "UPDATE Profiles
                     SET DetectedName=?1, IconPath=COALESCE(?2, IconPath), Available=1, UpdatedAt=?3
                     WHERE Id=?4",
                    params![profile.detected_name, profile.icon_path, now, id],
                )?;
            } else {
                transaction.execute(
                    "INSERT INTO Profiles
                     (BrowserType, ProfileId, DetectedName, IconPath, SortOrder, CreatedAt, UpdatedAt)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![
                        profile.browser_type as i64,
                        profile.profile_id,
                        profile.detected_name,
                        profile.icon_path,
                        next_sort + added,
                        now,
                    ],
                )?;
                added += 1;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn load_all_profiles(&self) -> anyhow::Result<Vec<Profile>> {
        let connection = self.open()?;
        let mut statement = connection.prepare(
            "SELECT Id, BrowserType, ProfileId, DetectedName, AliasName, Comment,
                    SortOrder, Favorite, Enabled, Available, IconPath, CreatedAt, UpdatedAt
             FROM Profiles
             ORDER BY SortOrder, Id",
        )?;
        let rows = statement.query_map([], profile_from_row)?;
        rows.collect::<Result<Vec<_>, _>>()
            .context("プロファイルを読み取れません")
    }

    pub fn find_profile(&self, id: i64) -> anyhow::Result<Option<Profile>> {
        Ok(self
            .load_all_profiles()?
            .into_iter()
            .find(|profile| profile.id == id))
    }

    pub fn load_selection_profiles(&self) -> anyhow::Result<Vec<Profile>> {
        let all = self.load_all_profiles()?;
        let mut favorites: Vec<_> = all
            .iter()
            .filter(|profile| profile.is_selectable() && profile.favorite)
            .take(MAX_FAVORITE_PROFILES)
            .cloned()
            .collect();
        favorites.extend(
            all.into_iter()
                .filter(|profile| profile.is_selectable() && !profile.favorite)
                .take(MAX_NORMAL_PROFILES),
        );
        Ok(favorites)
    }

    pub fn save_profile(&self, profile: &Profile) -> anyhow::Result<()> {
        let connection = self.open()?;
        Self::write_profile(&connection, profile)
    }

    fn write_profile(connection: &Connection, profile: &Profile) -> anyhow::Result<()> {
        connection.execute(
            "UPDATE Profiles
             SET AliasName=?1, Comment=?2, SortOrder=?3, Favorite=?4, Enabled=?5, UpdatedAt=?6
             WHERE Id=?7",
            params![
                profile.alias_name,
                profile.comment,
                profile.sort_order,
                profile.favorite,
                profile.enabled,
                unix_timestamp(),
                profile.id
            ],
        )?;
        Ok(())
    }

    pub fn save_preferences(
        &self,
        profiles: &[Profile],
        record_url_history: bool,
        escape_hold_duration_tenths: u32,
        open_profile_on_double_click: bool,
    ) -> anyhow::Result<()> {
        self.save_preferences_with_quad9(
            profiles,
            record_url_history,
            escape_hold_duration_tenths,
            open_profile_on_double_click,
            self.quad9_enabled()?,
        )
    }

    pub fn save_preferences_with_quad9(
        &self,
        profiles: &[Profile],
        record_url_history: bool,
        escape_hold_duration_tenths: u32,
        open_profile_on_double_click: bool,
        quad9_enabled: bool,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            profiles.iter().filter(|profile| profile.favorite).count() <= MAX_FAVORITE_PROFILES,
            "お気に入りに登録できるプロファイルは5件までです"
        );
        anyhow::ensure!(
            escape_hold_duration_in_range(escape_hold_duration_tenths),
            "ESC長押し時間が範囲外です"
        );
        let mut connection = self.open()?;
        let transaction = connection.transaction()?;
        for profile in profiles {
            Self::write_profile(&transaction, profile)?;
        }
        for (key, value) in [
            (SETTING_QUAD9_ENABLED, u32::from(quad9_enabled)),
            (SETTING_RECORD_URL_HISTORY, u32::from(record_url_history)),
            (
                SETTING_ESCAPE_HOLD_DURATION_TENTHS,
                escape_hold_duration_tenths,
            ),
            (
                SETTING_OPEN_PROFILE_ON_DOUBLE_CLICK,
                u32::from(open_profile_on_double_click),
            ),
        ] {
            upsert_setting(&transaction, key, &value.to_string())?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> anyhow::Result<Option<String>> {
        let connection = self.open()?;
        Ok(connection
            .query_row("SELECT Value FROM Settings WHERE Key=?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> anyhow::Result<()> {
        upsert_setting(&self.open()?, key, value)
    }

    /// 既定値と逆の値（既定OFFなら"1"、既定ONなら"0"）が明示された場合だけ切り替える。
    /// 欠落・不正値は既定値として扱う。
    fn flag(&self, key: &str, default: bool) -> anyhow::Result<bool> {
        Ok(match self.get_setting(key)? {
            Some(value) if default => value != "0",
            Some(value) => value == "1",
            None => default,
        })
    }

    fn set_flag(&self, key: &str, enabled: bool) -> anyhow::Result<()> {
        self.set_setting(key, if enabled { "1" } else { "0" })
    }

    pub fn initial_scan_completed(&self) -> anyhow::Result<bool> {
        self.flag(SETTING_INITIAL_SCAN_COMPLETED, false)
    }

    pub fn approved_domains(&self) -> anyhow::Result<Vec<String>> {
        let domains: Vec<String> = self
            .get_setting(SETTING_RISK_APPROVED_DOMAINS)?
            .map(|json| serde_json::from_str(&json))
            .transpose()?
            .unwrap_or_default();
        crate::risk::normalize_approved_domains(&domains)
    }

    /// 設定のない既存DBも、明示した1以外は外部照会しない。
    pub fn quad9_enabled(&self) -> anyhow::Result<bool> {
        self.flag(SETTING_QUAD9_ENABLED, false)
    }

    pub fn set_approved_domains(&self, domains: &[String]) -> anyhow::Result<()> {
        let domains = crate::risk::normalize_approved_domains(domains)?;
        self.set_setting(
            SETTING_RISK_APPROVED_DOMAINS,
            &serde_json::to_string(&domains)?,
        )
    }

    pub fn mark_initial_scan_completed(&self) -> anyhow::Result<()> {
        self.set_flag(SETTING_INITIAL_SCAN_COMPLETED, true)
    }

    pub fn record_url_history_enabled(&self) -> anyhow::Result<bool> {
        self.flag(SETTING_RECORD_URL_HISTORY, false)
    }

    pub fn set_record_url_history_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        self.set_flag(SETTING_RECORD_URL_HISTORY, enabled)
    }

    pub fn escape_hold_duration_tenths(&self) -> anyhow::Result<u32> {
        Ok(self
            .get_setting(SETTING_ESCAPE_HOLD_DURATION_TENTHS)?
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| escape_hold_duration_in_range(*value))
            .unwrap_or(DEFAULT_ESCAPE_HOLD_DURATION_TENTHS))
    }

    pub fn set_escape_hold_duration_tenths(&self, tenths: u32) -> anyhow::Result<()> {
        anyhow::ensure!(
            escape_hold_duration_in_range(tenths),
            "ESC長押し時間は0秒から10.0秒の範囲で指定してください"
        );
        self.set_setting(SETTING_ESCAPE_HOLD_DURATION_TENTHS, &tenths.to_string())
    }

    pub fn open_profile_on_double_click(&self) -> anyhow::Result<bool> {
        self.flag(
            SETTING_OPEN_PROFILE_ON_DOUBLE_CLICK,
            DEFAULT_OPEN_PROFILE_ON_DOUBLE_CLICK,
        )
    }

    pub fn set_open_profile_on_double_click(&self, enabled: bool) -> anyhow::Result<()> {
        self.set_flag(SETTING_OPEN_PROFILE_ON_DOUBLE_CLICK, enabled)
    }

    pub fn interruption_enabled(&self) -> anyhow::Result<bool> {
        self.flag(SETTING_INTERRUPTION_ENABLED, true)
    }

    pub fn set_interruption_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        self.set_flag(SETTING_INTERRUPTION_ENABLED, enabled)
    }

    pub fn load_default_rules(&self) -> anyhow::Result<Vec<DefaultRule>> {
        let connection = self.open()?;
        let mut statement = connection.prepare(
            "SELECT Id, ProfileId, Pattern, Enabled, SortOrder, CreatedAt, UpdatedAt
             FROM DefaultRules
             ORDER BY SortOrder, Id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(DefaultRule {
                id: row.get(0)?,
                profile_id: row.get::<_, Option<i64>>(1)?.unwrap_or(0),
                pattern: row.get(2)?,
                enabled: row.get(3)?,
                sort_order: row.get(4)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .context("既定ルールを読み取れません")
    }

    pub fn replace_default_rules(&self, rules: &[DefaultRule]) -> anyhow::Result<()> {
        let mut connection = self.open()?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM DefaultRules", [])?;
        for (index, rule) in rules.iter().enumerate() {
            let stored = crate::association::StoredRule::decode(&rule.pattern)?;
            let profile_id = if stored.is_some_and(|s| s.suppress_prompt) {
                None
            } else {
                Some(rule.profile_id)
            };
            transaction.execute(
                "INSERT INTO DefaultRules
                 (ProfileId, Pattern, Enabled, SortOrder, CreatedAt, UpdatedAt)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![
                    profile_id,
                    rule.pattern,
                    rule.enabled,
                    index as i64,
                    unix_timestamp(),
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn associate_domain(&self, profile_id: i64, patterns: &[String; 2]) -> anyhow::Result<()> {
        let mut connection = self.open()?;
        let transaction = connection.transaction()?;
        transaction.execute(
            "DELETE FROM DefaultRules WHERE Pattern=?1 OR Pattern=?2",
            params![patterns[0], patterns[1]],
        )?;
        transaction.execute("UPDATE DefaultRules SET SortOrder=SortOrder+2", [])?;
        for (order, pattern) in patterns.iter().enumerate() {
            transaction.execute(
                "INSERT INTO DefaultRules (ProfileId, Pattern, Enabled, SortOrder, CreatedAt, UpdatedAt)
                 VALUES (?1, ?2, 1, ?3, ?4, ?4)",
                params![profile_id, pattern, order as i64, unix_timestamp()],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// 同一条件・同一動作は更新する。他の規則の評価順序は変更しない。
    pub fn save_association(
        &self,
        profile_id: i64,
        rule: &crate::association::StoredRule,
    ) -> anyhow::Result<()> {
        let pattern = rule.encode()?;
        // 質問省略ルールはプロファイルに依存させない。
        let profile_id = if rule.suppress_prompt { 0 } else { profile_id };
        let mut rules = self.load_default_rules()?;
        let existing = rules.iter_mut().find(|entry| {
            crate::association::StoredRule::decode(&entry.pattern)
                .ok()
                .flatten()
                .is_some_and(|saved| {
                    saved.condition == rule.condition
                        && saved.suppress_prompt == rule.suppress_prompt
                })
        });
        if let Some(existing) = existing {
            existing.pattern = pattern;
            existing.profile_id = profile_id;
            existing.enabled = true;
        } else {
            rules.push(DefaultRule {
                id: 0,
                profile_id,
                pattern,
                enabled: true,
                sort_order: rules.len() as i64,
                created_at: 0,
                updated_at: 0,
            });
        }
        self.replace_default_rules(&rules)
    }

    /// Shiftで確認したスナップショットだけを更新し、別行への追加を行わない。
    pub fn replace_association_target(
        &self,
        expected: &DefaultRule,
        profile_id: i64,
        suppress_prompt: bool,
    ) -> anyhow::Result<()> {
        let pattern =
            if let Some(mut stored) = crate::association::StoredRule::decode(&expected.pattern)? {
                stored.suppress_prompt = suppress_prompt;
                stored.encode()?
            } else {
                ensure!(
                    !suppress_prompt,
                    "従来形式のルールでは登録先だけを変更できます"
                );
                expected.pattern.clone()
            };
        let affected = self.open()?.execute(
            "UPDATE DefaultRules SET ProfileId=?1, Pattern=?2, UpdatedAt=?3
             WHERE Id=?4 AND Pattern=?5 AND ProfileId IS ?6 AND Enabled=?7
             AND SortOrder=?8 AND CreatedAt=?9 AND UpdatedAt=?10",
            params![
                if suppress_prompt {
                    None
                } else {
                    Some(profile_id)
                },
                pattern,
                unix_timestamp(),
                expected.id,
                expected.pattern,
                if expected.profile_id == 0 {
                    None
                } else {
                    Some(expected.profile_id)
                },
                expected.enabled,
                expected.sort_order,
                expected.created_at,
                expected.updated_at
            ],
        )?;
        ensure!(
            affected == 1,
            "置換対象のルールが変更または削除されています。開き直してください"
        );
        Ok(())
    }

    pub fn association_prompt_suppressed(
        &self,
        url: &crate::url_input::ValidatedUrl,
    ) -> anyhow::Result<bool> {
        Ok(self.load_default_rules()?.iter().any(|rule| {
            rule.enabled
                && crate::association::suppresses_prompt(&rule.pattern)
                && crate::rules::matches(&rule.pattern, url.original())
        }))
    }

    pub fn record_url_pattern(&self, profile_id: i64, pattern: &str) -> anyhow::Result<()> {
        let connection = self.open()?;
        connection.execute(
            "INSERT INTO UrlHistory(ProfileId, Url, OpenedAt) VALUES (?1, ?2, ?3)",
            params![profile_id, pattern, unix_timestamp()],
        )?;
        Ok(())
    }

    #[cfg(test)]
    fn url_history_count(&self) -> anyhow::Result<i64> {
        let connection = self.open()?;
        Ok(connection.query_row("SELECT COUNT(*) FROM UrlHistory", [], |row| row.get(0))?)
    }

    #[cfg(test)]
    fn latest_url_pattern(&self) -> anyhow::Result<String> {
        let connection = self.open()?;
        Ok(connection.query_row(
            "SELECT Url FROM UrlHistory ORDER BY Id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )?)
    }

    fn open(&self) -> anyhow::Result<Connection> {
        if let Some(parent) = self.database_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(&self.database_path)
            .with_context(|| format!("DBを開けません: {}", self.database_path.display()))?;
        // foreign_keys はDBファイルではなく接続ごとの設定。
        connection.pragma_update(None, "foreign_keys", true)?;
        Ok(connection)
    }
}

fn schema_version(connection: &Connection) -> anyhow::Result<i64> {
    Ok(connection.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

fn upsert_setting(connection: &Connection, key: &str, value: &str) -> anyhow::Result<()> {
    connection.execute(
        "INSERT INTO Settings(Key, Value) VALUES (?1, ?2)
         ON CONFLICT(Key) DO UPDATE SET Value=excluded.Value",
        params![key, value],
    )?;
    Ok(())
}

fn profile_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Profile> {
    let browser_value: i64 = row.get(1)?;
    let browser_type = BrowserType::from_db(browser_value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Integer, error.into())
    })?;
    Ok(Profile {
        id: row.get(0)?,
        browser_type,
        profile_id: row.get(2)?,
        detected_name: row.get(3)?,
        alias_name: row.get(4)?,
        comment: row.get(5)?,
        sort_order: row.get(6)?,
        favorite: row.get(7)?,
        enabled: row.get(8)?,
        available: row.get(9)?,
        icon_path: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

fn unix_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_approval_is_persistent_normalized_revocable_and_rejects_wildcards() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("approval.db");
        let storage = Storage::new(&file);
        storage.initialize().unwrap();
        assert!(storage.approved_domains().unwrap().is_empty());
        storage
            .set_approved_domains(&["Microsoft-login.EXAMPLE.".into()])
            .unwrap();
        assert_eq!(
            Storage::new(&file).approved_domains().unwrap(),
            ["microsoft-login.example"]
        );
        assert!(storage.set_approved_domains(&["*.example".into()]).is_err());
        assert_eq!(
            storage.approved_domains().unwrap(),
            ["microsoft-login.example"]
        );
        storage.set_approved_domains(&[]).unwrap();
        assert!(Storage::new(&file).approved_domains().unwrap().is_empty());
    }

    #[test]
    fn preferences_are_atomic_and_reject_more_than_five_favorites() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        storage
            .sync_detected(
                &(0..6)
                    .map(|i| DetectedProfile {
                        browser_type: BrowserType::Edge,
                        profile_id: format!("Profile {i}"),
                        detected_name: format!("Profile {i}"),
                        icon_path: None,
                    })
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        let original = storage.load_all_profiles().unwrap();
        storage
            .save_preferences(&original, false, 10, true)
            .unwrap();
        // 成功した保存は更新時刻を変更する。拒否直前の状態を比較基準にする。
        let original = storage.load_all_profiles().unwrap();
        let mut changed = original.clone();
        for profile in &mut changed {
            profile.favorite = true;
        }
        assert!(storage.save_preferences(&changed, true, 23, false).is_err());
        assert_eq!(storage.load_all_profiles().unwrap(), original);
        changed[5].favorite = false;
        changed[0].alias_name = "更新後".into();
        storage
            .open()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_click BEFORE UPDATE ON Settings
            WHEN NEW.Key='open_profile_on_double_click' BEGIN SELECT RAISE(ABORT, 'test'); END;",
            )
            .unwrap();
        let before = std::fs::read(storage.database_path()).unwrap();
        assert!(storage.save_preferences(&changed, true, 23, false).is_err());
        assert_eq!(storage.load_all_profiles().unwrap(), original);
        assert!(!storage.record_url_history_enabled().unwrap());
        assert_eq!(storage.escape_hold_duration_tenths().unwrap(), 10);
        assert_eq!(std::fs::read(storage.database_path()).unwrap(), before);
        storage
            .open()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_click;")
            .unwrap();
        storage.save_preferences(&changed, true, 23, false).unwrap();
        assert_eq!(storage.load_all_profiles().unwrap()[0].alias_name, "更新後");
        assert!(storage.record_url_history_enabled().unwrap());
        assert_eq!(storage.escape_hold_duration_tenths().unwrap(), 23);
        assert!(!storage.open_profile_on_double_click().unwrap());
    }

    #[test]
    fn sync_preserves_user_fields_and_marks_missing_unavailable() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        storage
            .sync_detected(&[
                DetectedProfile {
                    browser_type: BrowserType::Edge,
                    profile_id: "Default".to_owned(),
                    detected_name: "Profile 1".to_owned(),
                    icon_path: None,
                },
                DetectedProfile {
                    browser_type: BrowserType::Chrome,
                    profile_id: "Profile 2".to_owned(),
                    detected_name: "Work".to_owned(),
                    icon_path: None,
                },
            ])
            .unwrap();
        let mut profile = storage.load_all_profiles().unwrap().remove(0);
        profile.alias_name = "会社".to_owned();
        profile.favorite = true;
        storage.save_profile(&profile).unwrap();

        storage
            .sync_detected(&[DetectedProfile {
                browser_type: BrowserType::Edge,
                profile_id: "Default".to_owned(),
                detected_name: "Renamed".to_owned(),
                icon_path: None,
            }])
            .unwrap();
        let profiles = storage.load_all_profiles().unwrap();
        let edge = profiles
            .iter()
            .find(|value| value.browser_type == BrowserType::Edge)
            .unwrap();
        let chrome = profiles
            .iter()
            .find(|value| value.browser_type == BrowserType::Chrome)
            .unwrap();
        assert_eq!(edge.alias_name, "会社");
        assert_eq!(edge.detected_name, "Renamed");
        assert!(edge.favorite);
        assert!(!chrome.available);
    }

    #[test]
    fn url_history_is_disabled_by_default_and_opt_in() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        assert!(!storage.record_url_history_enabled().unwrap());
        storage
            .sync_detected(&[DetectedProfile {
                browser_type: BrowserType::Edge,
                profile_id: "Default".to_owned(),
                detected_name: "Default".to_owned(),
                icon_path: None,
            }])
            .unwrap();
        let profile = storage.load_all_profiles().unwrap().remove(0);
        storage.set_record_url_history_enabled(true).unwrap();
        assert!(storage.record_url_history_enabled().unwrap());
        storage
            .record_url_pattern(profile.id, "https://example.com/*")
            .unwrap();
        assert_eq!(storage.url_history_count().unwrap(), 1);
        assert_eq!(
            storage.latest_url_pattern().unwrap(),
            "https://example.com/*"
        );
    }

    #[test]
    fn escape_hold_duration_defaults_to_zero_and_preserves_saved_values() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        assert_eq!(
            storage.escape_hold_duration_tenths().unwrap(),
            DEFAULT_ESCAPE_HOLD_DURATION_TENTHS
        );
        storage.set_escape_hold_duration_tenths(11).unwrap();
        assert_eq!(storage.escape_hold_duration_tenths().unwrap(), 11);
        assert_eq!(
            Storage::new(storage.database_path())
                .escape_hold_duration_tenths()
                .unwrap(),
            11
        );
        storage.set_escape_hold_duration_tenths(0).unwrap();
        assert_eq!(storage.escape_hold_duration_tenths().unwrap(), 0);
        assert!(storage.set_escape_hold_duration_tenths(101).is_err());
    }

    #[test]
    fn default_rules_and_click_behavior_are_saved() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        assert!(storage.open_profile_on_double_click().unwrap());
        storage.set_open_profile_on_double_click(false).unwrap();
        assert!(!storage.open_profile_on_double_click().unwrap());
        storage
            .sync_detected(&[DetectedProfile {
                browser_type: BrowserType::Edge,
                profile_id: "Default".to_owned(),
                detected_name: "Default".to_owned(),
                icon_path: None,
            }])
            .unwrap();
        let profile_id = storage.load_all_profiles().unwrap()[0].id;

        let rule = DefaultRule {
            id: 0,
            profile_id,
            pattern: "https://example.com/*".to_owned(),
            enabled: true,
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
        };
        storage
            .replace_default_rules(std::slice::from_ref(&rule))
            .unwrap();
        let saved = storage.load_default_rules().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].profile_id, rule.profile_id);
        assert_eq!(saved[0].pattern, rule.pattern);
        assert!(saved[0].enabled);

        let mut invalid = rule.clone();
        invalid.profile_id = profile_id + 1000;
        assert!(storage.replace_default_rules(&[rule, invalid]).is_err());
        assert_eq!(storage.load_default_rules().unwrap(), saved);
    }

    #[test]
    fn interruption_setting_and_domain_association_are_persistent() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        assert!(storage.interruption_enabled().unwrap());
        storage.set_interruption_enabled(false).unwrap();
        assert!(!storage.interruption_enabled().unwrap());
        storage
            .sync_detected(&[
                DetectedProfile {
                    browser_type: BrowserType::Edge,
                    profile_id: "Default".into(),
                    detected_name: "Edge".into(),
                    icon_path: None,
                },
                DetectedProfile {
                    browser_type: BrowserType::Chrome,
                    profile_id: "Default".into(),
                    detected_name: "Chrome".into(),
                    icon_path: None,
                },
            ])
            .unwrap();
        let profiles = storage.load_all_profiles().unwrap();
        let patterns = [
            "http://example.com/*".into(),
            "https://example.com/*".into(),
        ];
        storage.associate_domain(profiles[0].id, &patterns).unwrap();
        storage.associate_domain(profiles[1].id, &patterns).unwrap();
        let rules = storage.load_default_rules().unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].pattern, patterns[0]);
        assert_eq!(rules[1].pattern, patterns[1]);
        assert!(rules.iter().all(|rule| rule.profile_id == profiles[1].id));
    }

    #[test]
    fn migration_preserves_profiles_preferences_and_is_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        storage
            .sync_detected(&[DetectedProfile {
                browser_type: BrowserType::Edge,
                profile_id: "Default".into(),
                detected_name: "移行前".into(),
                icon_path: None,
            }])
            .unwrap();
        let mut profile = storage.load_all_profiles().unwrap()[0].clone();
        profile.alias_name = "表示名".into();
        profile.favorite = true;
        storage.save_profile(&profile).unwrap();
        let profiles = storage.load_all_profiles().unwrap();
        storage.set_escape_hold_duration_tenths(27).unwrap();
        storage.set_open_profile_on_double_click(false).unwrap();
        let connection = storage.open().unwrap();
        connection
            .execute_batch("DROP TABLE DefaultRules; PRAGMA user_version=2;")
            .unwrap();
        drop(connection);
        assert!(storage.schema_needs_migration().unwrap());
        storage.initialize().unwrap();
        storage.initialize().unwrap();
        assert!(!storage.schema_needs_migration().unwrap());
        assert_eq!(storage.escape_hold_duration_tenths().unwrap(), 27);
        assert!(!storage.open_profile_on_double_click().unwrap());
        assert!(storage.load_default_rules().unwrap().is_empty());
        assert_eq!(storage.load_all_profiles().unwrap(), profiles);
    }

    #[test]
    fn structured_rules_upsert_preserve_order_and_suppression_has_no_profile_dependency() {
        use crate::association::{StoredRule, UrlParts};
        use crate::url_input::ValidatedUrl;
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        storage
            .sync_detected(&[DetectedProfile {
                browser_type: BrowserType::Chrome,
                profile_id: "Default".into(),
                detected_name: "個人".into(),
                icon_path: None,
            }])
            .unwrap();
        let profile = storage.load_all_profiles().unwrap()[0].id;
        let url =
            ValidatedUrl::parse("https://apps.powerapps.com/play?tenantId=123&private=secret")
                .unwrap();
        let parts = UrlParts::new(&url);
        let mut selection = parts.defaults();
        selection.queries[0] = true;
        let route = StoredRule::new(parts.condition(&selection).unwrap(), false);
        storage.save_association(profile, &route).unwrap();
        storage.save_association(profile, &route).unwrap();
        let skip = StoredRule::new(parts.condition(&selection).unwrap(), true);
        storage.save_association(profile, &skip).unwrap();
        let rules = storage.load_default_rules().unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].pattern, route.encode().unwrap());
        assert_eq!(rules[1].profile_id, 0);
        assert!(storage.association_prompt_suppressed(&url).unwrap());
        storage
            .open()
            .unwrap()
            .execute("DELETE FROM Profiles WHERE Id=?1", [profile])
            .unwrap();
        assert_eq!(storage.load_default_rules().unwrap().len(), 1);
        assert!(storage.association_prompt_suppressed(&url).unwrap());
        assert!(
            !String::from_utf8_lossy(&std::fs::read(storage.database_path()).unwrap())
                .contains("secret")
        );
    }

    #[test]
    fn replacement_preserves_condition_identity_and_rejects_stale_snapshot() {
        use crate::association::{StoredRule, UrlParts};
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("replace.db"));
        storage.initialize().unwrap();
        storage
            .sync_detected(&["First", "Second"].map(|name| DetectedProfile {
                browser_type: BrowserType::Edge,
                profile_id: name.into(),
                detected_name: name.into(),
                icon_path: None,
            }))
            .unwrap();
        let profiles = storage.load_all_profiles().unwrap();
        let url = crate::url_input::ValidatedUrl::parse("https://example.com/a").unwrap();
        let parts = UrlParts::new(&url);
        let rule = StoredRule::new(parts.condition(&parts.defaults()).unwrap(), false);
        storage.save_association(profiles[0].id, &rule).unwrap();
        let before = storage.load_default_rules().unwrap()[0].clone();
        storage
            .replace_association_target(&before, profiles[1].id, false)
            .unwrap();
        let after = storage.load_default_rules().unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(
            (after[0].id, after[0].sort_order, &after[0].pattern),
            (before.id, before.sort_order, &before.pattern)
        );
        assert_eq!(after[0].profile_id, profiles[1].id);
        assert!(
            storage
                .replace_association_target(&before, profiles[0].id, false)
                .is_err()
        );
        storage
            .replace_association_target(&after[0], profiles[1].id, true)
            .unwrap();
        let skipped = storage.load_default_rules().unwrap();
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].profile_id, 0);
        storage
            .replace_association_target(&skipped[0], profiles[0].id, false)
            .unwrap();
        assert_eq!(
            storage.load_default_rules().unwrap()[0].pattern,
            before.pattern
        );
        let current = storage.load_default_rules().unwrap()[0].clone();
        assert!(
            storage
                .replace_association_target(&current, i64::MAX, false)
                .is_err()
        );
        assert_eq!(storage.load_default_rules().unwrap()[0], current);
        let mut legacy = current.clone();
        legacy.pattern = "https://example.com/*".into();
        storage.replace_default_rules(&[legacy]).unwrap();
        let legacy = storage.load_default_rules().unwrap()[0].clone();
        storage
            .replace_association_target(&legacy, profiles[1].id, false)
            .unwrap();
        let updated = storage.load_default_rules().unwrap()[0].clone();
        assert_eq!(updated.pattern, legacy.pattern);
        assert_eq!(updated.id, legacy.id);
        assert!(
            storage
                .replace_association_target(&updated, profiles[0].id, true)
                .is_err()
        );
    }

    #[test]
    fn quad9_is_off_until_explicitly_saved_and_keeps_transaction_boundaries() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("quad9.db"));
        storage.initialize().unwrap();
        assert!(!storage.quad9_enabled().unwrap());
        for value in ["true", "yes", "garbage", "0"] {
            storage.set_setting("quad9_enabled", value).unwrap();
            assert!(!storage.quad9_enabled().unwrap());
        }
        storage
            .save_preferences_with_quad9(&[], false, 10, true, true)
            .unwrap();
        assert!(
            Storage::new(storage.database_path())
                .quad9_enabled()
                .unwrap()
        );
        assert!(
            storage
                .save_preferences_with_quad9(&[], false, 101, true, false)
                .is_err()
        );
        assert!(storage.quad9_enabled().unwrap());
        storage.save_preferences(&[], false, 10, true).unwrap();
        assert!(storage.quad9_enabled().unwrap());
        storage
            .save_preferences_with_quad9(&[], false, 10, true, false)
            .unwrap();
        assert!(!storage.quad9_enabled().unwrap());
    }

    #[test]
    fn schema_three_upgrade_preserves_rule_ids_patterns_and_order() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        storage
            .sync_detected(&[DetectedProfile {
                browser_type: BrowserType::Chrome,
                profile_id: "Default".into(),
                detected_name: "個人".into(),
                icon_path: None,
            }])
            .unwrap();
        let profile = storage.load_all_profiles().unwrap()[0].id;
        storage
            .associate_domain(
                profile,
                &[
                    "http://example.com/*".into(),
                    "https://example.com/*".into(),
                ],
            )
            .unwrap();
        let before = storage.load_default_rules().unwrap();
        storage
            .open()
            .unwrap()
            .pragma_update(None, "user_version", 3)
            .unwrap();
        storage.initialize().unwrap();
        storage.initialize().unwrap();
        assert_eq!(before, storage.load_default_rules().unwrap());
        assert!(!storage.schema_needs_migration().unwrap());
    }

    #[test]
    fn newer_schema_is_rejected_without_modifying_the_database() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("test.db"));
        storage.initialize().unwrap();
        storage
            .open()
            .unwrap()
            .pragma_update(None, "user_version", 6)
            .unwrap();
        let before = std::fs::read(storage.database_path()).unwrap();
        assert!(storage.initialize().is_err());
        assert_eq!(std::fs::read(storage.database_path()).unwrap(), before);
    }

    #[test]
    fn schema_four_migrates_without_rewriting_rules_or_settings() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::new(temp.path().join("v4.db"));
        storage.initialize().unwrap();
        storage.set_setting("unrelated", "keep").unwrap();
        storage
            .open()
            .unwrap()
            .pragma_update(None, "user_version", 4)
            .unwrap();
        let rules = storage.load_default_rules().unwrap();
        assert!(storage.schema_needs_migration().unwrap());
        storage.initialize().unwrap();
        assert_eq!(
            storage.get_setting("unrelated").unwrap().as_deref(),
            Some("keep")
        );
        assert_eq!(storage.load_default_rules().unwrap(), rules);
        assert_eq!(
            storage
                .open()
                .unwrap()
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            5
        );
    }
}
