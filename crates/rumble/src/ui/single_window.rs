//! Windows of which at most one is open at a time (Settings, Server List, Talking UI, image viewer).
//!
//! `App::open_window` opens the window from a task, not before it returns (`gpui-pre` 0.3.16), and dropping
//! that task cancels the opening. So between the request and the window there is a moment in which a second
//! request must not open a second window, and a close request must still win. [`SingleWindow`] keeps both the
//! pending task and the handle for that. The handle is recorded by the window's own builder, in the same
//! update that creates the window: no window can exist without being tracked here.

use std::marker::PhantomData;

use gpui::{App, Context, Entity, Global, Render, Task, Window, WindowHandle, WindowOptions};

/// The one window showing `Content`; `Root` is the window's root view (`gpui_component::Root`, or `Content`
/// itself for a window without it).
pub struct SingleWindow<Content, Root = Content> {
    handle: Option<WindowHandle<Root>>,
    /// Dropping it cancels an opening that has not happened yet. This must be `open_window`'s own task: one
    /// that awaits it would be dropped only after the window had opened.
    opening: Option<Task<gpui::Result<WindowHandle<Root>>>>,
    _content: PhantomData<fn() -> Content>,
}

impl<Content, Root> Default for SingleWindow<Content, Root> {
    fn default() -> Self {
        Self { handle: None, opening: None, _content: PhantomData }
    }
}

impl<Content: 'static, Root: 'static> Global for SingleWindow<Content, Root> {}

impl<Content: 'static, Root: Render + 'static> SingleWindow<Content, Root> {
    /// The window's handle, if it was opened. The window may have been closed since: updating it then fails.
    pub fn handle(cx: &mut App) -> Option<WindowHandle<Root>> {
        cx.default_global::<Self>().handle
    }

    /// Whether the window was requested but does not exist yet.
    pub fn is_opening(cx: &mut App) -> bool {
        let state = cx.default_global::<Self>();
        state.handle.is_none() && state.opening.as_ref().is_some_and(|task| !task.is_ready())
    }

    /// Runs `f` on the open window. Returns whether there was one.
    pub fn update_open(cx: &mut App, f: impl FnOnce(&mut Root, &mut Window, &mut Context<Root>)) -> bool {
        let Some(handle) = Self::handle(cx) else { return false };
        if handle.update(cx, f).is_ok() {
            return true;
        }
        // Closed some other way (its close button, Esc): forget the dead handle.
        cx.default_global::<Self>().handle = None;
        false
    }

    /// Opens the window, in place of an opening still pending. The caller checks first, with
    /// [`Self::update_open`], that it is not open already.
    pub fn open(cx: &mut App, options: WindowOptions, build: impl FnOnce(&mut Window, &mut App) -> Entity<Root> + 'static) {
        let opening = cx.open_window(options, move |window, cx| {
            cx.default_global::<Self>().handle = window.window_handle().downcast();
            build(window, cx)
        });
        let state = cx.default_global::<Self>();
        state.handle = None;
        state.opening = Some(opening);
    }

    /// Closes the window if it is open, and cancels its opening if that is still pending.
    pub fn close(cx: &mut App) {
        let state = cx.default_global::<Self>();
        state.opening = None;
        if let Some(handle) = state.handle.take() {
            let _ = handle.update(cx, |_, window, _cx| window.remove_window());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{div, prelude::*, TestAppContext};

    struct Label(&'static str);

    impl Render for Label {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().child(self.0)
        }
    }

    type LabelWindow = SingleWindow<Label>;

    fn open(label: &'static str, cx: &mut App) {
        LabelWindow::open(cx, WindowOptions::default(), move |_window, cx| cx.new(|_| Label(label)));
    }

    #[gpui::test]
    fn a_requested_window_is_opening_then_open(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert!(!LabelWindow::is_opening(cx));
            open("first", cx);
            assert!(LabelWindow::is_opening(cx));
            assert!(!LabelWindow::update_open(cx, |_, _, _| ()));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(!LabelWindow::is_opening(cx));
            assert!(LabelWindow::update_open(cx, |label, _, _| assert_eq!(label.0, "first")));
        });
    }

    #[gpui::test]
    fn a_second_request_replaces_the_pending_one(cx: &mut TestAppContext) {
        cx.update(|cx| {
            open("first", cx);
            open("second", cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        cx.update(|cx| assert!(LabelWindow::update_open(cx, |label, _, _| assert_eq!(label.0, "second"))));
    }

    #[gpui::test]
    fn closing_cancels_a_pending_opening(cx: &mut TestAppContext) {
        cx.update(|cx| {
            open("first", cx);
            LabelWindow::close(cx);
            assert!(!LabelWindow::is_opening(cx));
        });
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
    }

    #[gpui::test]
    fn a_closed_window_can_be_opened_again(cx: &mut TestAppContext) {
        cx.update(|cx| open("first", cx));
        cx.run_until_parked();
        cx.update(LabelWindow::close);
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
        cx.update(|cx| {
            assert!(!LabelWindow::update_open(cx, |_, _, _| ()));
            open("second", cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
    }
}
