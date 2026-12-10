use patchfolio::storage::{AppSettings, Appearance, Language, ThemePalette};
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn language_resolution_respects_preference_and_system_script() {
    for name in ["zh", "zh_CN.UTF-8", "zh-SG", "zh-Hans-TW"] {
        assert_eq!(Language::System.resolve(Some(name)), "zh-CN");
    }
    for name in [
        None,
        Some("de-DE"),
        Some("zh-HK"),
        Some("zh-Hant-CN"),
        Some("en_US"),
    ] {
        assert_eq!(Language::System.resolve(name), "en");
    }
    assert_eq!(Language::English.resolve(Some("zh-Hans")), "en");
    assert_eq!(Language::Chinese.resolve(None), "zh-CN");
}

#[test]
fn choices_survive_reopening_and_can_return_to_system() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("new").join("settings.json");
    assert_eq!(AppSettings::load(&path).unwrap(), AppSettings::default());
    for language in [Language::Chinese, Language::English, Language::System] {
        let settings = AppSettings {
            language_preference: language,
            appearance: Appearance::Dark,
            ..AppSettings::default()
        };
        settings.save(&path).unwrap();
        assert_eq!(AppSettings::load(&path).unwrap(), settings);
    }
    std::fs::write(&path, "{").unwrap();
    assert!(AppSettings::load(&path).is_err());
}

#[test]
fn theme_preference_round_trips_and_older_settings_use_classic() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    std::fs::write(&path, r#"{"languagePreference":"en","appearance":"dark"}"#).unwrap();
    let old = AppSettings::load(&path).unwrap();
    assert_eq!(old.theme_palette, ThemePalette::Classic);
    assert_eq!(old.appearance, Appearance::Dark);
    assert_eq!(old.language_preference, Language::English);

    for theme_palette in [
        ThemePalette::Celadon,
        ThemePalette::Dusk,
        ThemePalette::Sand,
        ThemePalette::MistBlue,
        ThemePalette::Moss,
        ThemePalette::Rose,
        ThemePalette::Ink,
    ] {
        let settings = AppSettings {
            theme_palette,
            ..old.clone()
        };
        settings.save(&path).unwrap();
        assert_eq!(AppSettings::load(&path).unwrap(), settings);
    }
}

#[test]
fn preview_wrap_defaults_on_and_round_trips_when_disabled() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    std::fs::write(&path, r#"{"languagePreference":"en"}"#).unwrap();
    let mut settings = AppSettings::load(&path).unwrap();
    assert!(settings.preview_wrap);
    settings.preview_wrap = false;
    settings.save(&path).unwrap();
    assert_eq!(AppSettings::load(&path).unwrap(), settings);
}

#[test]
fn every_message_has_both_translations_and_the_same_variables() {
    let document: serde_json::Value =
        serde_saphyr::from_str(include_str!("../locales/ui.yml")).unwrap();
    let variables = |s: &str| -> BTreeSet<String> {
        s.split("%{")
            .skip(1)
            .map(|part| part.split_once('}').unwrap().0.to_owned())
            .collect()
    };
    for (key, entry) in document.as_object().unwrap() {
        if key == "_version" {
            continue;
        }
        let messages: BTreeMap<String, String> = serde_json::from_value(entry.clone()).unwrap();
        assert_eq!(
            messages.keys().collect::<Vec<_>>(),
            ["en", "zh-CN"],
            "{key}"
        );
        assert!(
            !messages["en"].is_empty() && !messages["zh-CN"].is_empty(),
            "{key}"
        );
        assert_eq!(
            variables(&messages["en"]),
            variables(&messages["zh-CN"]),
            "{key}"
        );
        for (locale, expected) in messages {
            assert_eq!(
                patchfolio::_rust_i18n_translate(&locale, key),
                expected,
                "{key}"
            );
        }
    }
}
