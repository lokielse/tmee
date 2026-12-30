//! What the windows have in common that ask something at launch, before anything of Tmee starts
//! (`library_missing`, `settings_unreadable`).

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::Button;
use gpui_kit::*;

/// Nothing else of Tmee shows yet: a window that is closed without an answer would leave an app
/// nobody can see.
pub(crate) fn quit_when_closed(window: &mut Window, cx: &mut App) {
    window.on_window_should_close(cx, |_, cx| {
        cx.quit();
        true
    });
}

pub(crate) fn button(id: &'static str, button: Button) -> Div {
    div().flex_none().debug_selector(move || id.into()).child(button)
}

/// The window: what happened, what else can be done, why the last answer did not work (with its
/// selector), and the answers.
pub(crate) fn page(title: &'static str, what: String, otherwise: String, note: Option<(&'static str, String)>, left: Vec<Div>, right: Vec<Div>, cx: &App) -> Div {
    let t = cx.theme();
    let buttons = div().flex().flex_shrink_0().items_center().gap_2().children(left).child(div().flex_1()).children(right);
    let note = note.map(|(id, note)| div().debug_selector(move || id.into()).text_sm().text_color(t.warning).child(note));
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_3()
        .p_5()
        .bg(t.background)
        .text_color(t.foreground)
        .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(title))
        .child(div().text_sm().child(what))
        .child(div().text_sm().text_color(t.muted_foreground).child(otherwise))
        .child(div().flex_1().min_h_0().children(note))
        .child(buttons)
}

/// Opens the window; quits when it cannot open.
pub(crate) fn open<V: Render>(cx: &mut App, build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(520.0), px(300.0)), cx))),
        titlebar: Some(TitlebarOptions { title: Some("Tmee".into()), ..Default::default() }),
        is_resizable: false,
        is_minimizable: false,
        focus: true,
        ..Default::default()
    };
    cx.activate(true);
    let task = gpui_kit::open_window(options, cx, build);
    cx.spawn(async move |cx| {
        if let Err(e) = task.await {
            // Nothing can be asked: better no Tmee than one that guesses.
            eprintln!("tmee: cannot open the window that asks how to go on: {e}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
}
