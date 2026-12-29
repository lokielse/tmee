//! Tmee in Chinese. A process speaks one language, so these tests have a binary of their own:
//! every one of them starts by choosing Chinese, and none expects English.
#![cfg(target_os = "macos")]

use tmee_app::app_state::folder_language;
use tmee_app::l10n::{Language, language, tr};
use tmee_app::library_window::{LibraryModel, default_speaker_name, duration_label, started_at_label_at_offset};
use tmee_app::menu_model::{folder_language_items, folder_language_note, language_items, language_label, translation_items};
use tmee_app::shortcut;
use tmee_app::updates::{UNREACHABLE, Updates, Version};
use tmee_capture::macos::speech::{LangStatus, LanguageOption};
use tmee_store::Library;

fn chinese() {
    tmee_app::speak(Language::ChineseSimplified);
    assert_eq!(language(), Language::ChineseSimplified);
    // What the components bring along (the "Cancel" of an alert) is in the same language.
    assert_eq!(&*gpui_kit::component::locale(), "zh-CN");
}

fn option(id: &str, name: &str, status: LangStatus) -> LanguageOption {
    LanguageOption { id: id.into(), name: name.into(), status }
}

#[test]
fn languages_have_their_chinese_names_in_the_order_of_their_sound() {
    chinese();
    // As macOS lists them: in English, by their English names.
    let options = [
        option("en-US", "English (United States)", LangStatus::Installed),
        option("fr-FR", "French (France)", LangStatus::Installed),
        option("de-DE", "German (Germany)", LangStatus::Installed),
        option("ja-JP", "Japanese (Japan)", LangStatus::Installed),
        option("ko-KR", "Korean (South Korea)", LangStatus::Downloadable),
    ];
    let titles: Vec<_> = language_items(&options, "ja-JP").into_iter().map(|i| (i.title, i.checked)).collect();
    // dé, fǎ, rì, yīng: by code point 日 would come before 法. What is downloaded first comes last.
    assert_eq!(
        titles,
        [("德语（德国）".to_owned(), false), ("法语（法国）".to_owned(), false), ("日语（日本）".to_owned(), true), ("英语（美国）".to_owned(), false), ("韩语（韩国） — 需下载".to_owned(), false)]
    );
    let to: Vec<_> = translation_items(&options, "", false).into_iter().map(|i| i.title).collect();
    assert_eq!(to.last().map(String::as_str), Some("韩语（韩国） — 需在系统设置中下载"));

    assert_eq!(language_label("zh-Hans"), "简体中文");
    // A language that is chosen but not listed is named too.
    assert_eq!(language_items(&[], "de-DE")[0].title, "德语（德国）");
    assert_eq!(folder_language_items("de-DE")[0].title, "德语（德国）");
    assert_eq!(folder_language_note("Kunden"), "在“Kunden”的设置中指定");
}

#[test]
fn the_inbox_has_its_chinese_name_and_other_folders_keep_theirs() {
    chinese();
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(&dir.path().join("tmee.sqlite"), &dir.path().join("Library")).unwrap();
    lib.create_folder("Atlas").unwrap();
    let model = LibraryModel::load(&lib).unwrap();
    let names: Vec<_> = model.sections().iter().map(|s| s.folder.name.as_str()).collect();
    assert_eq!(names, ["收件箱", "Atlas"]);
    // The library itself is the same in every language.
    assert_eq!(lib.list_folders().unwrap()[0].name, "Inbox");
    // Where the settings name the folder a recording goes to.
    lib.set_folder_language(&lib.inbox(), Some("de-DE")).unwrap();
    assert_eq!(folder_language(&lib, None), Some(("收件箱".to_owned(), "de-DE".to_owned())));
}

#[test]
fn times_and_lengths_are_said_in_chinese() {
    chinese();
    assert_eq!(duration_label(Some(2_940_000)), "49 分钟");
    assert_eq!(duration_label(Some(3_900_000)), "1 小时 05 分钟");
    // 2025-12-18 10:02:00 UTC.
    assert_eq!(started_at_label_at_offset(1_766_052_120_000, 8 * 3600), "12月18日 18:02");
    assert_eq!(shortcut::symbols("Ctrl+Alt+Space"), "⌃⌥空格");
}

#[test]
fn sentences_with_parts_and_sentences_kept_as_constants_are_chinese() {
    chinese();
    let v = |minor| Version::parse(&format!("0.{minor}.0")).unwrap();
    let updates = Updates { checking: false, available: Some(v(5)), last: Some(Ok(())) };
    assert_eq!(updates.sentence(v(4)), "Tmee 0.5.0 可以下载了。你现在用的是 0.4.0。");
    // A sentence that was kept in English where it was made is translated where it is shown.
    let failed = Updates { checking: false, available: None, last: Some(Err(UNREACHABLE.into())) };
    assert_eq!(failed.sentence(v(4)), "连不上 GitHub。网络通吗？");
    assert_eq!(tr("Cancel"), "取消");
}

#[test]
fn a_speaker_nobody_named_has_a_chinese_name() {
    chinese();
    assert_eq!(default_speaker_name(2), "说话人 2");
}

#[test]
fn what_a_provider_misses_is_said_in_chinese() {
    chinese();
    let anthropic = tmee_ai::presets().into_iter().find(|p| p.id == "anthropic").unwrap();
    let missing = tmee_ai::build(&anthropic, None).err().unwrap().to_string();
    assert_eq!(missing, "还没有为 Anthropic 添加 API 密钥，请到设置中处理。");
    // In Settings the sentence does not send the user there.
    assert_eq!(missing.replace(tr(" in Settings."), tr(".")), "还没有为 Anthropic 添加 API 密钥。");
    assert_eq!(tmee_ai::AiError::Cancelled.to_string(), "已停止。");
}
