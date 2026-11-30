//! Periodic notes and moment formats, against the Periodic Notes plugin's
//! obsidian-daily-notes-interface and moment's `en` locale.

use std::path::Path;
use std::sync::Arc;

use chrono::{Datelike, NaiveDate, TimeZone};
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::moment_format::format;
use turbovault_tools::periodic::{
    Period, get_periodic_note, note_path_in, period_start_in, settings, week_rules,
};
use turbovault_vault::VaultManager;

fn write(root: &Path, path: &str, content: &str) {
    let full = root.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, content).unwrap();
}

async fn manager(root: &Path) -> Arc<VaultManager> {
    let mut config = ConfigProfile::Development.create_config();
    config.vaults = vec![VaultConfig::builder("v", root).build().unwrap()];
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    manager
}

fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

#[tokio::test]
async fn an_iso_weekly_note_gets_the_sunday_that_ends_its_week() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(
        root,
        ".obsidian/community-plugins.json",
        r#"["periodic-notes"]"#,
    );
    write(
        root,
        ".obsidian/plugins/periodic-notes/data.json",
        r#"{"weekly":{"enabled":true,"format":"GGGG-[W]WW","folder":"Weekly","template":"Templates/Week"}}"#,
    );
    write(
        root,
        "Templates/Week.md",
        "{{title}}: {{monday:YYYY-MM-DD}} to {{sunday:YYYY-MM-DD}} (ISO week of Sunday: {{sunday:GGGG-[W]WW}})\n",
    );
    let manager = manager(root).await;
    let now = day(2026, 10, 14).and_hms_opt(9, 0, 0).unwrap();

    let note = get_periodic_note(&manager, Period::Weekly, day(2026, 10, 14), now, true, "m")
        .await
        .unwrap();
    assert_eq!(note.path, "Weekly/2026-W42.md");
    assert_eq!(note.date, "2026-10-12");
    assert_eq!(
        note.content.as_deref(),
        Some("2026-W42: 2026-10-12 to 2026-10-18 (ISO week of Sunday: 2026-W42)\n")
    );
}

#[test]
fn long_date_tokens_are_rendered() {
    let at = day(2026, 10, 14).and_hms_opt(14, 7, 5).unwrap();
    assert_eq!(format(at, "LL").unwrap(), "October 14, 2026");
    assert_eq!(format(at, "L").unwrap(), "10/14/2026");
    assert_eq!(format(at, "LT").unwrap(), "2:07 PM");
    assert_eq!(
        format(at, "dddd, LLL").unwrap(),
        "Wednesday, October 14, 2026 2:07 PM"
    );
}

#[test]
fn the_unix_timestamp_is_the_instant_the_local_time_names() {
    let at = day(2026, 10, 14).and_hms_opt(14, 7, 5).unwrap();
    let rendered: i64 = format(at, "X").unwrap().parse().unwrap();
    let right = chrono::Local
        .from_local_datetime(&at)
        .single()
        .unwrap()
        .timestamp();
    assert_eq!(rendered, right);
}

#[tokio::test]
async fn periodic_notes_templates_fill_the_way_the_plugin_does() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(
        root,
        ".obsidian/community-plugins.json",
        r#"["periodic-notes"]"#,
    );
    write(
        root,
        ".obsidian/plugins/periodic-notes/data.json",
        r#"{"daily":{"enabled":true,"folder":"Daily","template":"Templates/Day"},
            "monthly":{"enabled":true,"folder":"Monthly","template":"Templates/Month"}}"#,
    );
    write(
        root,
        "Templates/Day.md",
        "next: {{date+1d:YYYY-MM-DD}}\nyear:{{date: YYYY}}\nback: {{date-1M}}\nat {{time}}\n{{date}} {{yesterday}} {{tomorrow}}\n",
    );
    write(root, "Templates/Month.md", "{{title}} / {{date}}\n");
    let manager = manager(root).await;
    let now = day(2026, 10, 14).and_hms_opt(9, 5, 0).unwrap();

    let monthly = get_periodic_note(&manager, Period::Monthly, day(2026, 10, 14), now, true, "m")
        .await
        .unwrap();
    assert_eq!(monthly.settings.source, "periodic-notes");
    assert_eq!(monthly.content.as_deref(), Some("2026-10 / 2026-10\n"));

    let daily = get_periodic_note(&manager, Period::Daily, day(2026, 10, 14), now, true, "m")
        .await
        .unwrap();
    assert_eq!(
        daily.content.as_deref(),
        Some(
            "next: 2026-10-15\nyear:2026\nback: 2026-09-14\nat 09:05\n2026-10-14 2026-10-13 2026-10-15\n"
        )
    );
}

#[test]
fn the_default_weekly_name_follows_the_vaults_calendar_locale() {
    let dir = TempDir::new().unwrap();
    let weekly = settings(dir.path(), Period::Weekly).unwrap();
    assert_eq!(weekly.format, "gggg-[W]ww");

    let name = |root: &Path, date: NaiveDate| {
        let week = week_rules(root).unwrap();
        let start = period_start_in(Period::Weekly, date, &weekly.format, week);
        note_path_in(&weekly, start, week).unwrap()
    };

    // No locale setting in the vault: moment's en rules.
    assert_eq!(name(dir.path(), day(2026, 10, 18)), "2026-W43.md");
    assert_eq!(name(dir.path(), day(2027, 3, 10)), "2027-W11.md");

    // The Calendar plugin sets a Monday-start locale: its weeks are the ISO
    // ones, so Sunday 2026-10-18 is still in week 42.
    write(
        dir.path(),
        ".obsidian/community-plugins.json",
        r#"["calendar"]"#,
    );
    write(
        dir.path(),
        ".obsidian/plugins/calendar/data.json",
        r#"{"weekStart":"locale","localeOverride":"en-gb"}"#,
    );
    assert_eq!(name(dir.path(), day(2026, 10, 18)), "2026-W42.md");
    let midweek = day(2027, 3, 10);
    assert_eq!(name(dir.path(), midweek), "2027-W10.md");
    assert_eq!(midweek.iso_week().week(), 10);

    // A week start set on its own keeps the locale's week 1 rule.
    write(
        dir.path(),
        ".obsidian/plugins/calendar/data.json",
        r#"{"weekStart":"monday","localeOverride":"system-default"}"#,
    );
    assert_eq!(name(dir.path(), day(2026, 10, 18)), "2026-W42.md");

    // A disabled plugin's settings don't count.
    write(dir.path(), ".obsidian/community-plugins.json", "[]");
    assert_eq!(name(dir.path(), day(2026, 10, 18)), "2026-W43.md");
}
