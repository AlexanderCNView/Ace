//! Clean Sequel Ace modal overlays & sheets.

mod confirm;
mod editors;
mod group;
mod io;
mod query;
mod server;
mod settings;
mod structure;

use crate::gui::root::AceApp;
use crate::gui::state::ModalState;
use crate::gui::theme::Palette;
use crate::i18n::{t, Msg};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex, Icon, Sizable as _};
use gpui_kit::*;

impl AceApp {
    pub(crate) fn render_modal_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = Palette::for_app(cx);
        let close = cx.listener(|this, _, _, cx| this.close_modal(cx));
        if matches!(self.modal, Some(ModalState::Settings { .. })) {
            let card = self.render_settings_modal(window, p, cx);
            return Some(modal_backdrop(card, close).into_any_element());
        }
        let modal = self.modal.as_ref()?;

        let card: AnyElement = self
            .render_confirm_modals(modal, p, cx)
            .or_else(|| self.render_sync_confirm_modal(modal, p, cx))
            .or_else(|| self.render_editor_modals(modal, p, cx))
            .or_else(|| self.render_structure_modals(modal, p, cx))
            .or_else(|| self.render_query_modals(modal, p, cx))
            .or_else(|| self.render_group_modals(modal, p, cx))
            .or_else(|| self.render_io_modals(modal, p, cx))
            .or_else(|| self.render_server_modals(modal, p, cx))
            .expect("every ModalState variant is rendered");

        // Backdrop + centered modal.
        // Occlude so wheel events cannot reach scrollers behind the overlay
        // (DataTable's ScrollableMask handles the wheel in the capture phase
        // and would otherwise scroll the main list instead of the dialog).
        Some(modal_backdrop(card, close).into_any_element())
    }
}

pub(crate) fn modal_backdrop(
    card: AnyElement,
    close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id("modal-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(rgba(0x00000066))
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.))
        .on_click(close)
        .child(card)
}

pub(crate) fn modal_shell(
    title: impl Into<SharedString>,
    width: Pixels,
    p: Palette,
    cx: &mut Context<AceApp>,
    body: AnyElement,
    footer: AnyElement,
) -> AnyElement {
    modal_shell_with_close(
        title,
        width,
        p,
        body,
        footer,
        cx.listener(|this, _, _, cx| this.close_modal(cx)),
    )
}

pub(crate) fn modal_shell_with_close(
    title: impl Into<SharedString>,
    width: Pixels,
    p: Palette,
    body: AnyElement,
    footer: AnyElement,
    close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let title: SharedString = title.into();
    v_flex()
        .id("modal-card")
        .w(width)
        .max_w_full()
        .rounded(px(10.))
        .overflow_hidden()
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .shadow_lg()
        .on_click(|_, _, cx| {
            cx.stop_propagation();
        })
        // Header
        .child(
            h_flex()
                .h(px(40.))
                .w_full()
                .px(px(16.))
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(p.hairline)
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(title),
                )
                .child(
                    Button::new("mdl-x")
                        .ghost()
                        .xsmall()
                        .accessibility_label(t(Msg::Close))
                        .icon(Icon::new(Lucide::X).size(px(13.)))
                        .on_click(close),
                ),
        )
        // Body
        .child(div().w_full().p(px(16.)).child(body))
        // Footer
        .child(
            div()
                .w_full()
                .px(px(16.))
                .py(px(12.))
                .border_t_1()
                .border_color(p.hairline)
                .child(footer),
        )
        .into_any_element()
}

pub(crate) fn modal_row(
    label: impl Into<SharedString>,
    field: impl IntoElement,
    p: Palette,
) -> AnyElement {
    let label: SharedString = label.into();
    h_flex()
        .w_full()
        .gap(px(10.))
        .items_center()
        .child(
            div()
                .w(px(98.))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(p.text_secondary)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(field))
        .into_any_element()
}

pub(crate) fn kv_line(k: impl Into<SharedString>, v: &str, p: Palette) -> AnyElement {
    let k: SharedString = k.into();
    h_flex()
        .w_full()
        .gap(px(12.))
        .child(
            div()
                .w(px(140.))
                .text_xs()
                .text_color(p.text_muted)
                .child(k),
        )
        .child(
            div()
                .flex_1()
                .text_xs()
                .text_color(p.text)
                .child(v.to_string()),
        )
        .into_any_element()
}
