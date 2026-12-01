//! Thin horizontal progress bar for cloud storage quotas and sync progress.

use gpui::{App, Pixels, StyleRefinement, Window, div, prelude::*, relative};

use crate::theme;

/// A thin horizontal progress bar (determinate or indeterminate).
///
/// Uses [`theme::R_FULL`] pill corners, [`theme::wash_strong`] for the track, and either
/// [`theme::usage_fill`] (when [`Self::storage`] is set) or [`theme::signal`] for the fill.
#[derive(IntoElement)]
#[must_use]
pub struct ProgressBar {
    /// Progress in `0.0..=1.0`, or `None` for an indeterminate bar.
    fraction: Option<f32>,
    height: Pixels,
    storage: bool,
    refine: StyleRefinement,
}

impl ProgressBar {
    /// A progress bar showing `fraction` (`0.0..=1.0`), or indeterminate when `None`.
    pub fn new(fraction: Option<f32>) -> Self {
        Self {
            fraction,
            height: theme::s_6(),
            storage: false,
            refine: StyleRefinement::default(),
        }
    }

    /// Sets the bar height (defaults to [`theme::s_6`]).
    pub fn height(mut self, height: Pixels) -> Self {
        self.height = height;
        self
    }

    /// Uses storage-usage coloring ([`theme::usage_fill`], turning to danger when nearly full).
    pub fn storage(mut self, storage: bool) -> Self {
        self.storage = storage;
        self
    }
}

impl Styled for ProgressBar {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for ProgressBar {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            fraction,
            height,
            storage,
            refine,
        } = self;
        let fill_fraction = fraction.map_or(0.35, |f| f.clamp(0.0, 1.0));
        let fill_color = if storage {
            theme::usage_fill(fill_fraction)
        } else {
            theme::signal()
        };
        let mut track = div()
            .w_full()
            .h(height)
            .rounded(theme::R_FULL)
            .bg(theme::wash_strong())
            .overflow_hidden()
            .child(
                div()
                    .h_full()
                    .w(relative(fill_fraction))
                    .rounded(theme::R_FULL)
                    .bg(fill_color),
            );
        track.style().refine(&refine);
        track
    }
}
