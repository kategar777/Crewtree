//! The window's motion. Repeating animations are only drawn while something
//! runs, so an idle window doesn't redraw.

use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt as _, Hsla, SharedString, Transformation, div, ease_out_quint,
    percentage, pulsating_between, px, svg,
};

fn id(key: impl Into<String>) -> SharedString {
    SharedString::from(key.into())
}

fn once(millis: u64) -> Animation {
    Animation::new(Duration::from_millis(millis)).with_easing(ease_out_quint())
}

fn forever(millis: u64) -> Animation {
    Animation::new(Duration::from_millis(millis)).repeat()
}

/// Fades and rises into place the first time `key` is drawn.
pub fn appear(key: impl Into<String>, child: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .child(child)
        .with_animation(id(key), once(260), |el, t| {
            el.opacity(t).pt(px(10. * (1. - t)))
        })
}

/// Fades in over whatever is behind.
pub fn fade(key: impl Into<String>, child: impl IntoElement) -> impl IntoElement {
    div()
        .size_full()
        .child(child)
        .with_animation(id(key), once(220), |el, t| el.opacity(t))
}

/// Like `appear`, but each later `place` in a list starts a little after.
pub fn cascade(key: impl Into<String>, place: usize, child: impl IntoElement) -> impl IntoElement {
    let wait = 30. * place.min(12) as f32;
    let total = wait + 260.;
    let ease = ease_out_quint();
    let animation = Animation::new(Duration::from_millis(total as u64))
        .with_easing(move |t| ease(((t * total - wait) / 260.).clamp(0., 1.)));
    div()
        .flex()
        .flex_col()
        .flex_none()
        .child(child)
        .with_animation(id(key), animation, |el, t| {
            el.opacity(t).pl(px(12. * (1. - t)))
        })
}

/// A column that slides to `width` when `open`, and away when not.
pub fn slide(
    key: &str,
    open: bool,
    width: f32,
    child: impl IntoElement + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .min_h_0()
        .overflow_hidden()
        .child(child)
        .with_animation(id(format!("{key}-{open}")), once(240), move |el, t| {
            let shown = if open { t } else { 1. - t };
            el.w(px(width * shown)).opacity(shown)
        })
}

/// A dot that breathes while its work is going on.
pub fn breathing(key: impl Into<String>, tint: Hsla) -> impl IntoElement {
    div()
        .size(px(8.))
        .flex_none()
        .rounded_full()
        .bg(tint)
        .with_animation(
            id(key),
            forever(1100).with_easing(pulsating_between(0.25, 1.0)),
            |el, t| el.opacity(t),
        )
}

pub fn spinner(key: impl Into<String>, size: f32, tint: Hsla) -> impl IntoElement {
    svg()
        .path("multiharness/circle-notch.svg")
        .size(px(size))
        .flex_none()
        .text_color(tint)
        .with_animation(id(key), forever(900), |el, t| {
            el.with_transformation(Transformation::rotate(percentage(t)))
        })
}

/// A highlight that sweeps along the words.
pub fn shimmer(key: impl Into<String>, text: String, tint: Hsla) -> impl IntoElement {
    div()
        .flex()
        .text_color(tint)
        .with_animation(id(key), forever(1600), move |el, t| {
            let length = text.chars().count() as f32;
            let at = t * (length + 8.) - 4.;
            el.children(text.chars().enumerate().map(|(index, letter)| {
                let glow = (1. - (index as f32 - at).abs() / 4.).max(0.);
                let letter = if letter == ' ' { '\u{a0}' } else { letter };
                div().opacity(0.45 + 0.55 * glow).child(letter.to_string())
            }))
        })
}

/// Three dots that rise in turn, shown while a reply is being made.
pub fn dots(key: impl Into<String>, tint: Hsla) -> impl IntoElement {
    div().flex().items_end().gap_1().h(px(14.)).with_animation(
        id(key),
        forever(1000),
        move |el, t| {
            el.children((0..3).map(|dot| {
                let phase = (t - dot as f32 * 0.16).rem_euclid(1.);
                let lift = (phase * std::f32::consts::TAU).sin().max(0.);
                div()
                    .size(px(6.))
                    .mb(px(5. * lift))
                    .rounded_full()
                    .bg(tint)
                    .opacity(0.35 + 0.65 * lift)
            }))
        },
    )
}
