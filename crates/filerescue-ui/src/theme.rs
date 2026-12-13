use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Margin, Pos2, Stroke, TextStyle, Vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Dark,
    Light,
}

impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Dark, Self::Light];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }

    pub fn to_preference(self) -> egui::ThemePreference {
        match self {
            Self::System => egui::ThemePreference::System,
            Self::Dark => egui::ThemePreference::Dark,
            Self::Light => egui::ThemePreference::Light,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    // Canvas & ambient glow
    pub backdrop_base: Color32,
    pub orb_primary: Color32,
    pub orb_secondary: Color32,
    pub orb_tertiary: Color32,

    // Acrylic glass surfaces (translucent)
    pub glass_panel: Color32,
    pub glass_bar: Color32,
    pub glass_card: Color32,
    pub glass_card_hover: Color32,
    pub glass_card_selected: Color32,
    pub glass_input: Color32,
    pub glass_button: Color32,
    pub glass_button_hover: Color32,
    pub glass_table_header: Color32,
    pub glass_table_even: Color32,
    pub glass_table_odd: Color32,
    pub glass_table_hover: Color32,
    pub glass_modal: Color32,

    // Specular borders
    pub border_glass: Color32,
    pub border_subtle: Color32,
    pub border_accent: Color32,

    // Text
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub text_on_accent: Color32,

    // Accents & semantic colors
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_soft: Color32,

    pub emerald: Color32,
    pub emerald_hover: Color32,
    pub emerald_soft: Color32,

    pub amber: Color32,
    pub amber_bg: Color32,
    pub amber_border: Color32,

    pub danger: Color32,
    pub danger_bg: Color32,
    pub danger_border: Color32,

    pub info: Color32,
    pub info_bg: Color32,
}

impl Palette {
    pub fn dark() -> Self {
        Self {
            backdrop_base: Color32::from_rgb(10, 14, 23),
            orb_primary: Color32::from_rgba_unmultiplied(56, 130, 246, 36),
            orb_secondary: Color32::from_rgba_unmultiplied(16, 185, 129, 26),
            orb_tertiary: Color32::from_rgba_unmultiplied(139, 92, 246, 28),

            glass_panel: Color32::from_rgba_unmultiplied(18, 24, 38, 205),
            glass_bar: Color32::from_rgba_unmultiplied(15, 20, 33, 218),
            glass_card: Color32::from_rgba_unmultiplied(28, 36, 56, 170),
            glass_card_hover: Color32::from_rgba_unmultiplied(38, 49, 76, 195),
            glass_card_selected: Color32::from_rgba_unmultiplied(37, 74, 138, 175),
            glass_input: Color32::from_rgba_unmultiplied(15, 20, 32, 210),
            glass_button: Color32::from_rgba_unmultiplied(38, 48, 72, 190),
            glass_button_hover: Color32::from_rgba_unmultiplied(54, 68, 102, 215),
            glass_table_header: Color32::from_rgba_unmultiplied(26, 34, 52, 220),
            glass_table_even: Color32::from_rgba_unmultiplied(20, 26, 40, 140),
            glass_table_odd: Color32::from_rgba_unmultiplied(25, 33, 50, 155),
            glass_table_hover: Color32::from_rgba_unmultiplied(46, 62, 96, 175),
            glass_modal: Color32::from_rgba_unmultiplied(19, 25, 40, 242),

            border_glass: Color32::from_rgba_unmultiplied(255, 255, 255, 30),
            border_subtle: Color32::from_rgba_unmultiplied(255, 255, 255, 16),
            border_accent: Color32::from_rgba_unmultiplied(96, 165, 250, 185),

            text_primary: Color32::from_rgb(241, 245, 249),
            text_secondary: Color32::from_rgb(203, 213, 225),
            text_muted: Color32::from_rgb(148, 163, 184),
            text_on_accent: Color32::from_rgb(255, 255, 255),

            accent: Color32::from_rgb(59, 130, 246),
            accent_hover: Color32::from_rgb(96, 165, 250),
            accent_soft: Color32::from_rgba_unmultiplied(59, 130, 246, 42),

            emerald: Color32::from_rgb(16, 185, 129),
            emerald_hover: Color32::from_rgb(52, 211, 153),
            emerald_soft: Color32::from_rgba_unmultiplied(16, 185, 129, 40),

            amber: Color32::from_rgb(251, 191, 36),
            amber_bg: Color32::from_rgba_unmultiplied(120, 72, 12, 115),
            amber_border: Color32::from_rgba_unmultiplied(251, 191, 36, 140),

            danger: Color32::from_rgb(248, 113, 113),
            danger_bg: Color32::from_rgba_unmultiplied(127, 29, 29, 125),
            danger_border: Color32::from_rgba_unmultiplied(248, 113, 113, 135),

            info: Color32::from_rgb(96, 165, 250),
            info_bg: Color32::from_rgba_unmultiplied(30, 64, 175, 55),
        }
    }

    pub fn light() -> Self {
        Self {
            backdrop_base: Color32::from_rgb(236, 242, 250),
            orb_primary: Color32::from_rgba_unmultiplied(59, 130, 246, 38),
            orb_secondary: Color32::from_rgba_unmultiplied(16, 185, 129, 30),
            orb_tertiary: Color32::from_rgba_unmultiplied(139, 92, 246, 26),

            glass_panel: Color32::from_rgba_unmultiplied(255, 255, 255, 182),
            glass_bar: Color32::from_rgba_unmultiplied(255, 255, 255, 205),
            glass_card: Color32::from_rgba_unmultiplied(255, 255, 255, 190),
            glass_card_hover: Color32::from_rgba_unmultiplied(244, 248, 255, 235),
            glass_card_selected: Color32::from_rgba_unmultiplied(219, 234, 254, 225),
            glass_input: Color32::from_rgba_unmultiplied(255, 255, 255, 220),
            glass_button: Color32::from_rgba_unmultiplied(241, 245, 249, 220),
            glass_button_hover: Color32::from_rgba_unmultiplied(226, 232, 240, 240),
            glass_table_header: Color32::from_rgba_unmultiplied(241, 245, 249, 225),
            glass_table_even: Color32::from_rgba_unmultiplied(255, 255, 255, 145),
            glass_table_odd: Color32::from_rgba_unmultiplied(248, 250, 252, 165),
            glass_table_hover: Color32::from_rgba_unmultiplied(219, 234, 254, 170),
            glass_modal: Color32::from_rgba_unmultiplied(255, 255, 255, 245),

            border_glass: Color32::from_rgba_unmultiplied(15, 23, 42, 28),
            border_subtle: Color32::from_rgba_unmultiplied(15, 23, 42, 18),
            border_accent: Color32::from_rgba_unmultiplied(37, 99, 235, 195),

            text_primary: Color32::from_rgb(15, 23, 42),
            text_secondary: Color32::from_rgb(51, 65, 85),
            text_muted: Color32::from_rgb(100, 116, 139),
            text_on_accent: Color32::from_rgb(255, 255, 255),

            accent: Color32::from_rgb(37, 99, 235),
            accent_hover: Color32::from_rgb(29, 78, 216),
            accent_soft: Color32::from_rgba_unmultiplied(37, 99, 235, 26),

            emerald: Color32::from_rgb(5, 150, 105),
            emerald_hover: Color32::from_rgb(4, 120, 87),
            emerald_soft: Color32::from_rgba_unmultiplied(5, 150, 105, 26),

            amber: Color32::from_rgb(180, 83, 9),
            amber_bg: Color32::from_rgba_unmultiplied(254, 243, 199, 225),
            amber_border: Color32::from_rgba_unmultiplied(217, 119, 6, 155),

            danger: Color32::from_rgb(185, 28, 28),
            danger_bg: Color32::from_rgba_unmultiplied(254, 226, 226, 225),
            danger_border: Color32::from_rgba_unmultiplied(220, 38, 38, 140),

            info: Color32::from_rgb(29, 78, 216),
            info_bg: Color32::from_rgba_unmultiplied(219, 234, 254, 180),
        }
    }
}

pub fn configure_typography_and_spacing(ctx: &egui::Context) {
    ctx.style_mut(|style| {
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(20.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Body,
            FontId::new(14.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(14.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(12.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(13.5, FontFamily::Monospace),
        );

        style.spacing.item_spacing = Vec2::new(8.0, 7.0);
        style.spacing.button_padding = Vec2::new(12.0, 7.0);
        style.spacing.interact_size = Vec2::new(40.0, 26.0);
        style.spacing.window_margin = Margin::same(14);
        style.animation_time = 0.16;
    });
}

pub fn apply_theme_visuals(ctx: &egui::Context, mode: ThemeMode) -> Palette {
    ctx.set_theme(mode.to_preference());
    let is_dark = match mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => ctx.theme() == egui::Theme::Dark,
    };

    let p = if is_dark {
        Palette::dark()
    } else {
        Palette::light()
    };

    let mut visuals = if is_dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.window_fill = p.glass_modal;
    visuals.window_stroke = Stroke::new(1.0_f32, p.border_glass);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.faint_bg_color = p.glass_card;
    visuals.extreme_bg_color = p.glass_input;

    visuals.override_text_color = Some(p.text_primary);
    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.text_on_accent);

    let radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.bg_fill = p.glass_card;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border_subtle);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text_secondary);
    visuals.widgets.noninteractive.corner_radius = radius;

    visuals.widgets.inactive.bg_fill = p.glass_button;
    visuals.widgets.inactive.weak_bg_fill = p.glass_button;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border_glass);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.inactive.corner_radius = radius;

    visuals.widgets.hovered.bg_fill = p.glass_button_hover;
    visuals.widgets.hovered.weak_bg_fill = p.glass_button_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.2_f32, p.border_accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.hovered.corner_radius = radius;

    visuals.widgets.active.bg_fill = p.accent;
    visuals.widgets.active.weak_bg_fill = p.accent;
    visuals.widgets.active.bg_stroke = Stroke::new(1.2_f32, p.accent_hover);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text_on_accent);
    visuals.widgets.active.corner_radius = radius;

    ctx.set_visuals(visuals);
    p
}

pub fn paint_acrylic_backdrop(ctx: &egui::Context, p: &Palette, pulse: f32) {
    let rect = ctx.screen_rect();
    let painter = ctx.layer_painter(egui::LayerId::background());

    painter.rect_filled(rect, 0.0, p.backdrop_base);

    // Subtle atmospheric ambient orbs behind the frosted glass panels
    let drift = pulse * 14.0;
    paint_soft_orb(
        &painter,
        Pos2::new(rect.left() + rect.width() * 0.14 + drift, rect.top() + rect.height() * 0.18),
        rect.width().max(600.0) * 0.34,
        p.orb_primary,
    );
    paint_soft_orb(
        &painter,
        Pos2::new(rect.right() - rect.width() * 0.16 - drift, rect.bottom() - rect.height() * 0.16),
        rect.width().max(600.0) * 0.32,
        p.orb_secondary,
    );
    paint_soft_orb(
        &painter,
        Pos2::new(rect.center().x, rect.top() + rect.height() * 0.45),
        rect.width().max(600.0) * 0.28,
        p.orb_tertiary,
    );
}

fn paint_soft_orb(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32) {
    let base_a = color.a() as f32;
    let steps = 5;
    for i in 0..steps {
        let t = (i + 1) as f32 / steps as f32;
        let r = radius * t;
        let alpha = ((base_a / steps as f32) * (1.2 - t * 0.5)).clamp(1.0, 255.0) as u8;
        let c = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
        painter.circle_filled(center, r, c);
    }
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color32::from_rgba_unmultiplied(
        (a.r() as f32 * inv + b.r() as f32 * t) as u8,
        (a.g() as f32 * inv + b.g() as f32 * t) as u8,
        (a.b() as f32 * inv + b.b() as f32 * t) as u8,
        (a.a() as f32 * inv + b.a() as f32 * t) as u8,
    )
}
