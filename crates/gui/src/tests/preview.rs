use super::*;
use crate::{
    browser::EntryKind,
    panels::{Kind, browser_tab::BrowserTab},
    support::{at, entry, item, report, vault_session},
};
use gpui::{Context, IntoElement, Render, TestAppContext, Window, div};

#[gpui::test]
fn details_discards_an_old_result_when_the_selection_returns_to_the_same_file(
    cx: &mut gpui::TestAppContext,
) {
    let model = cx.new(|_| ());
    let selected = |name| Selection {
        tab: model.entity_id(),
        item: item(name, EntryKind::File),
        entry: entry(name, EntryKind::File),
    };
    let mut preview = PreviewState::default();
    let (old, _) = preview.start(Some(selected("notes.txt"))).unwrap();
    preview.start(Some(selected("other.txt")));
    let (latest, _) = preview.start(Some(selected("notes.txt"))).unwrap();
    preview.finish(old, Some(Preview::Text("old".into())));
    assert!(preview.result.is_none());
    assert!(preview.pending);
    preview.finish(latest, Some(Preview::Text("latest".into())));
    assert!(matches!(preview.result, Some(Preview::Text(text)) if text.as_str() == "latest"));
}

struct DetailsHost {
    panel: Entity<SidePanel>,
}

impl Render for DetailsHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(self.panel.clone())
    }
}

#[gpui::test]
fn a_new_details_panel_previews_an_already_selected_file(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = vault_session(dir.path(), &["v"]);
    std::fs::create_dir_all(dir.path().join("v/docs")).unwrap();
    std::fs::write(dir.path().join("v/docs/notes.txt"), b"hello preview").unwrap();
    let binding = session.app().bind("v").unwrap();
    let report = report(
        at("v", "/docs").with_binding(binding),
        vec![entry("notes.txt", EntryKind::File)],
    );
    let (host, cx) = cx.add_window_view(|window, cx| {
        let model = cx.new(|_| Model::new(session, report));
        let tab = BrowserTab::new(model.clone(), None, window, cx);
        tab.update(cx, |tab, _| tab.browser.select_only("notes.txt".into()));
        model.update(cx, |model, _| model.displayed.push(tab.downgrade()));
        let panel = cx.new(|cx| SidePanel::new(Kind::Details, model.clone(), window, cx));
        DetailsHost { panel }
    });
    crate::support::wait_for(cx, |cx| {
        host.read(cx).panel.read(cx).preview.result.is_some()
    });
    cx.read(|cx| {
        let preview = &host.read(cx).panel.read(cx).preview;
        assert!(
            matches!(&preview.result, Some(Preview::Text(text)) if text.as_str() == "hello preview")
        );
    });
}

#[gpui::test]
fn a_stale_preview_refusal_reaches_the_activity_panel(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::runtime::Runtime::init(cx).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let session = vault_session(dir.path(), &["v"]);
    std::fs::create_dir_all(dir.path().join("v/docs")).unwrap();
    std::fs::write(dir.path().join("v/docs/notes.txt"), b"old preview").unwrap();
    let binding = session.app().bind("v").unwrap();
    let location = at("v", "/docs").with_binding(binding);
    let report = report(location, vec![entry("notes.txt", EntryKind::File)]);

    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = done.clone();
    let dir_path = dir.path().to_path_buf();
    let session_for_replace = session.clone();
    cx.update(|cx| {
        crate::runtime::spawn(cx, async move {
            let replacement =
                crate::support::replace_vault(&session_for_replace, &dir_path, "v").await;
            std::fs::create_dir_all(replacement.join("docs")).unwrap();
            std::fs::write(replacement.join("docs/notes.txt"), b"replacement preview").unwrap();
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !done.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "replacing the vault didn't finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    struct PreviewHost {
        panel: Entity<SidePanel>,
        model: Entity<Model>,
    }

    impl Render for PreviewHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child(self.panel.clone())
        }
    }

    let (host, cx) = cx.add_window_view(|window, cx| {
        let model = cx.new(|_| Model::new(session.clone(), report));
        let tab = BrowserTab::new(model.clone(), None, window, cx);
        tab.update(cx, |tab, _| tab.browser.select_only("notes.txt".into()));
        model.update(cx, |model, _| model.displayed.push(tab.downgrade()));
        let panel = cx.new(|cx| SidePanel::new(Kind::Details, model.clone(), window, cx));
        PreviewHost { panel, model }
    });
    let summary = "Couldn't preview “notes.txt”: “v” was removed or replaced.";
    crate::support::wait_for(cx, |cx| {
        host.read(cx)
            .model
            .read(cx)
            .activity
            .newest_first()
            .any(|entry| entry.summary == summary)
    });
    cx.read(|cx| {
        let host = host.read(cx);
        assert!(host.panel.read(cx).preview.result.is_none());
        let entry = host
            .model
            .read(cx)
            .activity
            .newest_first()
            .find(|entry| entry.summary == summary)
            .unwrap();
        assert_eq!(entry.level, crate::notice::Level::Error);
    });
}
