//! Curated 3-theme design system for `aoqi-ui`:
//! - [`ThemeKind::ObsidianDark`] ("星蓝鎏金" — 奥奇游戏蓝金主题)
//! - [`ThemeKind::DaylightSilk`] ("晴空琉璃")
//! - [`ThemeKind::MidnightNeon`] ("深海星夜")

use aoqi_protocol::ThemeKind;
use egui::style::{HandleShape, Selection, WidgetVisuals, Widgets};
use egui::{
    Color32, Context, CornerRadius, CursorIcon, FontFamily, FontId, Margin, Shadow, Stroke, Style,
    TextStyle, Vec2, Visuals,
};

/// Complete semantic color palette shared by all `aoqi-ui` components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub theme: ThemeKind,
    pub is_dark: bool,
    pub canvas_bg: Color32,
    pub topbar_bg: Color32,
    pub sidebar_bg: Color32,
    pub card_bg: Color32,
    pub card_elevated_bg: Color32,
    pub stage_bg: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_soft: Color32,
    pub secondary_accent: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub on_accent: Color32,
}

impl ThemePalette {
    /// Return the curated palette tokens for `theme`.
    pub fn for_theme(theme: ThemeKind) -> Self {
        match theme {
            // Default: Aoqi Legend in-game celestial royal blue & burnished gold
            ThemeKind::ObsidianDark => Self {
                theme,
                is_dark: true,
                canvas_bg: Color32::from_rgb(0x0D, 0x16, 0x2A),
                topbar_bg: Color32::from_rgb(0x10, 0x1C, 0x32),
                sidebar_bg: Color32::from_rgb(0x0D, 0x17, 0x2A),
                card_bg: Color32::from_rgb(0x17, 0x27, 0x41),
                card_elevated_bg: Color32::from_rgb(0x23, 0x3B, 0x5F),
                stage_bg: Color32::from_rgb(0x07, 0x10, 0x21),
                border: Color32::from_rgb(0x3A, 0x54, 0x76),
                border_strong: Color32::from_rgb(0xD8, 0xA8, 0x45),
                accent: Color32::from_rgb(0xF0, 0xB9, 0x38),
                accent_hover: Color32::from_rgb(0xFF, 0xD5, 0x6B),
                accent_soft: Color32::from_rgba_unmultiplied(0xF0, 0xB9, 0x38, 42),
                secondary_accent: Color32::from_rgb(0x4D, 0xA8, 0xFF),
                success: Color32::from_rgb(0x42, 0xD6, 0x9A),
                warning: Color32::from_rgb(0xF6, 0xB9, 0x3B),
                danger: Color32::from_rgb(0xFF, 0x87, 0x91),
                text_primary: Color32::from_rgb(0xF2, 0xF7, 0xFF),
                text_secondary: Color32::from_rgb(0xA9, 0xC5, 0xE8),
                text_muted: Color32::from_rgb(0x9C, 0xB2, 0xCC),
                on_accent: Color32::from_rgb(0x2A, 0x15, 0x00),
            },
            // Light: Aoqi crystal ice-blue & gold trim (matches Pet Bag light panel)
            ThemeKind::DaylightSilk => Self {
                theme,
                is_dark: false,
                canvas_bg: Color32::from_rgb(0xEA, 0xF3, 0xFC),
                topbar_bg: Color32::from_rgb(0xF7, 0xFB, 0xFF),
                sidebar_bg: Color32::from_rgb(0xEE, 0xF6, 0xFE),
                card_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                card_elevated_bg: Color32::from_rgb(0xE6, 0xF1, 0xFC),
                stage_bg: Color32::from_rgb(0x0B, 0x17, 0x2E),
                border: Color32::from_rgb(0xB8, 0xD3, 0xEE),
                border_strong: Color32::from_rgb(0xD4, 0x96, 0x1E),
                accent: Color32::from_rgb(0xE2, 0x9D, 0x18),
                accent_hover: Color32::from_rgb(0xF0, 0xB1, 0x32),
                accent_soft: Color32::from_rgba_unmultiplied(0xE2, 0x9D, 0x18, 34),
                secondary_accent: Color32::from_rgb(0x1D, 0x73, 0xD1),
                success: Color32::from_rgb(0x0C, 0x96, 0x67),
                warning: Color32::from_rgb(0xD4, 0x7B, 0x0A),
                danger: Color32::from_rgb(0xD9, 0x2D, 0x4B),
                text_primary: Color32::from_rgb(0x10, 0x27, 0x4C),
                text_secondary: Color32::from_rgb(0x3D, 0x5B, 0x82),
                text_muted: Color32::from_rgb(0x47, 0x61, 0x7F),
                on_accent: Color32::from_rgb(0x2A, 0x15, 0x00),
            },
            // Dark Starlight: Deep starry sapphire & frost cyan
            ThemeKind::MidnightNeon => Self {
                theme,
                is_dark: true,
                canvas_bg: Color32::from_rgb(0x07, 0x0F, 0x1F),
                topbar_bg: Color32::from_rgb(0x0B, 0x16, 0x2C),
                sidebar_bg: Color32::from_rgb(0x0A, 0x14, 0x28),
                card_bg: Color32::from_rgb(0x10, 0x20, 0x3E),
                card_elevated_bg: Color32::from_rgb(0x16, 0x2C, 0x52),
                stage_bg: Color32::from_rgb(0x04, 0x08, 0x12),
                border: Color32::from_rgb(0x23, 0x44, 0x7A),
                border_strong: Color32::from_rgb(0x52, 0xC7, 0xFF),
                accent: Color32::from_rgb(0x52, 0xC7, 0xFF),
                accent_hover: Color32::from_rgb(0x84, 0xDB, 0xFF),
                accent_soft: Color32::from_rgba_unmultiplied(0x52, 0xC7, 0xFF, 36),
                secondary_accent: Color32::from_rgb(0xF0, 0xB9, 0x38),
                success: Color32::from_rgb(0x38, 0xD9, 0xA9),
                warning: Color32::from_rgb(0xF5, 0xC2, 0x42),
                danger: Color32::from_rgb(0xF2, 0x64, 0x78),
                text_primary: Color32::from_rgb(0xF0, 0xF7, 0xFF),
                text_secondary: Color32::from_rgb(0x9C, 0xBC, 0xE3),
                text_muted: Color32::from_rgb(0x92, 0xAC, 0xCF),
                on_accent: Color32::from_rgb(0x06, 0x1A, 0x30),
            },
        }
    }

    /// Cycle to the next theme in order.
    pub fn next_theme(theme: ThemeKind) -> ThemeKind {
        match theme {
            ThemeKind::ObsidianDark => ThemeKind::DaylightSilk,
            ThemeKind::DaylightSilk => ThemeKind::MidnightNeon,
            ThemeKind::MidnightNeon => ThemeKind::ObsidianDark,
        }
    }

    /// Return a subtle tinted background derived from `color`.
    pub fn tint_bg(&self, color: Color32) -> Color32 {
        let alpha = if self.is_dark { 34 } else { 24 };
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
    }

    /// Return a subtle border derived from `color`.
    pub fn tint_border(&self, color: Color32) -> Color32 {
        let alpha = if self.is_dark { 110 } else { 95 };
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
    }
}

/// Apply the design system tokens, typography scale, spacing, and visuals for
/// `theme` onto `ctx`, returning the corresponding [`ThemePalette`].
pub fn apply_theme(ctx: &Context, theme: ThemeKind) -> ThemePalette {
    let p = ThemePalette::for_theme(theme);
    let egui_theme = if p.is_dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    ctx.set_theme(egui_theme);

    let mut style = Style::default();
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(16.0, FontFamily::Proportional),
    );
    style
        .text_styles
        .insert(TextStyle::Body, FontId::new(13.0, FontFamily::Proportional));
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(12.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(11.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(12.0, FontFamily::Monospace),
    );

    style.spacing.item_spacing = Vec2::new(6.0, 5.0);
    style.spacing.button_padding = Vec2::new(8.0, 4.0);
    style.spacing.window_margin = Margin::same(10);
    style.spacing.indent = 12.0;
    style.spacing.interact_size = Vec2::new(32.0, 22.0);
    style.spacing.slider_width = 120.0;
    style.spacing.combo_width = 136.0;

    let mut visuals = if p.is_dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.dark_mode = p.is_dark;
    visuals.override_text_color = Some(p.text_primary);
    visuals.weak_text_color = Some(p.text_secondary);
    visuals.panel_fill = p.canvas_bg;
    visuals.window_fill = p.card_bg;
    visuals.window_stroke = Stroke::new(1.0, p.border);
    visuals.window_corner_radius = CornerRadius::same(7);
    visuals.menu_corner_radius = CornerRadius::same(6);
    visuals.window_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(if p.is_dark { 110 } else { 32 }),
    };
    visuals.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 12,
        spread: 0,
        color: Color32::from_black_alpha(if p.is_dark { 100 } else { 28 }),
    };

    visuals.faint_bg_color = p.card_elevated_bg;
    visuals.extreme_bg_color = if p.is_dark {
        Color32::from_rgb(
            p.canvas_bg.r().saturating_sub(2),
            p.canvas_bg.g().saturating_sub(2),
            p.canvas_bg.b().saturating_sub(2),
        )
    } else {
        Color32::from_rgb(0xF0, 0xF4, 0xFA)
    };
    visuals.text_edit_bg_color = Some(p.card_elevated_bg);
    visuals.hyperlink_color = p.accent;
    visuals.warn_fg_color = p.warning;
    visuals.error_fg_color = p.danger;
    visuals.slider_trailing_fill = true;
    visuals.handle_shape = HandleShape::Circle;
    visuals.interact_cursor = Some(CursorIcon::PointingHand);

    visuals.selection = Selection {
        bg_fill: p.accent_soft,
        stroke: Stroke::new(1.2, p.accent),
    };

    let hover_bg = if p.is_dark {
        Color32::from_rgb(
            p.card_elevated_bg.r().saturating_add(14),
            p.card_elevated_bg.g().saturating_add(18),
            p.card_elevated_bg.b().saturating_add(26),
        )
    } else {
        Color32::from_rgb(0xE2, 0xEA, 0xF6)
    };

    let active_bg = if p.is_dark {
        Color32::from_rgb(
            p.card_elevated_bg.r().saturating_add(22),
            p.card_elevated_bg.g().saturating_add(28),
            p.card_elevated_bg.b().saturating_add(40),
        )
    } else {
        Color32::from_rgb(0xD3, 0xE0, 0xF4)
    };

    visuals.widgets = Widgets {
        noninteractive: WidgetVisuals {
            bg_fill: p.card_bg,
            weak_bg_fill: p.card_bg,
            bg_stroke: Stroke::new(1.0, p.border),
            corner_radius: CornerRadius::same(5),
            fg_stroke: Stroke::new(1.0, p.text_primary),
            expansion: 0.0,
        },
        inactive: WidgetVisuals {
            bg_fill: p.card_elevated_bg,
            weak_bg_fill: p.card_elevated_bg,
            bg_stroke: Stroke::new(1.0, p.border),
            corner_radius: CornerRadius::same(5),
            fg_stroke: Stroke::new(1.0, p.text_primary),
            expansion: 0.0,
        },
        hovered: WidgetVisuals {
            bg_fill: hover_bg,
            weak_bg_fill: hover_bg,
            bg_stroke: Stroke::new(1.0, p.secondary_accent),
            corner_radius: CornerRadius::same(5),
            fg_stroke: Stroke::new(1.2, p.text_primary),
            expansion: 0.0,
        },
        active: WidgetVisuals {
            bg_fill: active_bg,
            weak_bg_fill: active_bg,
            bg_stroke: Stroke::new(1.2, p.accent),
            corner_radius: CornerRadius::same(5),
            fg_stroke: Stroke::new(1.4, p.text_primary),
            expansion: 0.0,
        },
        open: WidgetVisuals {
            bg_fill: hover_bg,
            weak_bg_fill: hover_bg,
            bg_stroke: Stroke::new(1.2, p.accent),
            corner_radius: CornerRadius::same(5),
            fg_stroke: Stroke::new(1.0, p.text_primary),
            expansion: 0.0,
        },
    };

    style.visuals = visuals;
    ctx.set_style_of(egui_theme, style);
    p
}
