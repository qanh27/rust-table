//! The one sheet over the window, and the ones waiting their turn
//! (DESIGN.md, One sheet at a time).

use super::*;

impl Sheet {
    /// Gives the sheet the focus: its field where it has one to type in.
    fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            Sheet::Picker(p) => p.input.update(cx, |i, cx| i.focus(window, cx)),
            Sheet::Confirming(c) => match &c.typed {
                Some((_, field)) => field.update(cx, |f, cx| f.focus(window, cx)),
                None => c.focus.focus(window, cx),
            },
            Sheet::Viewer(v) => v.focus.focus(window, cx),
            Sheet::Failure(f) => f.focus.focus(window, cx),
            Sheet::Export(e) => e.focus.focus(window, cx),
            Sheet::Import(i) => i.focus.focus(window, cx),
            Sheet::Ending(e) => e.focus.focus(window, cx),
            Sheet::Guard(g) => g.focus.focus(window, cx),
        }
    }
}

impl WorkspaceWindow {
    /// Opens a sheet the user asked for; while another is up it does
    /// nothing (a sheet is window-modal). Whether it opened.
    pub(super) fn open_sheet(
        &mut self,
        sheet: Sheet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.sheet.is_some() {
            return false;
        }
        self.show(sheet, window, cx);
        true
    }

    /// A failure a job ended with: shown now, or when the sheet up closes.
    pub(super) fn raise_failure(
        &mut self,
        failure: Failure,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet.is_some() {
            self.queued.push_back(Waiting::Failure(failure));
        } else {
            self.show(Sheet::Failure(failure), window, cx);
        }
    }

    /// With no sheet up, shows the next one waiting. Called as a sheet's
    /// answer ends it, and on every render, so none waits behind a sheet
    /// that's gone.
    pub(super) fn show_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sheet.is_some() {
            return;
        }
        match self.queued.pop_front() {
            Some(Waiting::Ask {
                job,
                statements,
                typed,
                note,
            }) => self.ask(job, statements, typed, note, window, cx),
            Some(Waiting::Failure(f)) => self.show(Sheet::Failure(f), window, cx),
            None => {}
        }
    }

    fn show(&mut self, sheet: Sheet, window: &mut Window, cx: &mut Context<Self>) {
        // The first of a run of sheets keeps where the focus was; one that
        // follows finds it on the window's own (the last one closed).
        if self.sheet_return.is_none() {
            self.sheet_return = window.focused(cx).filter(|f| *f != self.focus);
        }
        sheet.focus(window, cx);
        self.sheet = Some(sheet);
        cx.notify();
    }
}

impl WorkspaceWindow {
    /// The open failure notice's title and error (tests): a truncate, a
    /// drop, an export or an import.
    pub fn failure(&self) -> Option<(String, DbError)> {
        let f = self.sheet.as_ref().and_then(Sheet::failure)?;
        Some((f.title.clone(), f.error.clone()))
    }

    /// The failure notice's import lines: where it stopped, what stays.
    pub fn failure_lines(&self) -> Option<(Option<String>, Option<String>)> {
        let f = self.sheet.as_ref().and_then(Sheet::failure)?;
        Some((f.row.clone(), f.after.clone()))
    }

    pub(super) fn failure_overlay(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let f = self.sheet.as_ref().and_then(Sheet::failure)?;
        let (title, hint) = match connect_result::failed(&f.error) {
            connect_result::Note::Failed { title, hint, .. } => (title, hint),
            connect_result::Note::Ok(t) => (t, String::new()),
        };
        let dialog = ConfirmDialog {
            choice: Choice::Hidden,
            other: Some(("OK".into(), Box::new(Cancel))),
            ..ConfirmDialog::new(
                f.title.clone().into(),
                f.connection.clone().into(),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(metrics::SPACE[1]))
                    .child(
                        div()
                            .font(fonts::ui(FontWeight::BOLD))
                            .text_color(color(p.err))
                            .child(format!("{}{title}", f.row.as_deref().unwrap_or(""))),
                    )
                    .when(!hint.is_empty(), |d| d.child(hint))
                    .when_some(f.after.clone(), |d, after| d.child(after))
                    .into_any_element(),
                SharedString::default(),
            )
        };
        Some(
            sheet_layer(
                cx,
                |this, window, cx| {
                    close_sheet(this, Sheet::into_failure, window, cx);
                },
                None,
            )
            .child(dialog.render(&f.focus, p))
            .into_any_element(),
        )
    }
}
