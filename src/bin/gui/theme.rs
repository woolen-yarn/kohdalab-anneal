//! KohdaLab family appearance (tokens sampled from IV/TRKR/PLE/Shutter).

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, Color32, CornerRadius, FontId, Stroke, TextStyle, Vec2};

pub const BG: Color32 = Color32::from_rgb(0x12, 0x13, 0x17);
pub const PANEL: Color32 = Color32::from_rgb(0x1A, 0x1B, 0x20);
pub const INPUT: Color32 = Color32::from_rgb(0x14, 0x15, 0x19);
pub const BUTTON: Color32 = Color32::from_rgb(0x2D, 0x2E, 0x35);
pub const BORDER: Color32 = Color32::from_rgb(0x38, 0x3A, 0x43);
pub const TEXT: Color32 = Color32::from_rgb(0xEB, 0xEC, 0xF1);
pub const MUTED: Color32 = Color32::from_rgb(0xA0, 0xA3, 0xB0);
pub const SELECTION: Color32 = Color32::from_rgb(0x30, 0x5B, 0x9E);
pub const PRIMARY: Color32 = Color32::from_rgb(0x30, 0x6B, 0xD6);
pub const STOP: Color32 = Color32::from_rgb(0xAD, 0x45, 0x4C);
pub const PLOT_BLUE: Color32 = Color32::from_rgb(0x66, 0xAE, 0xFF);
pub const TEAL: Color32 = Color32::from_rgb(0x3F, 0xD7, 0xC2);
pub const AMBER: Color32 = Color32::from_rgb(0xF5, 0xB7, 0x52);
pub const PURPLE: Color32 = Color32::from_rgb(0xB3, 0x9B, 0xF8);
pub const ERROR: Color32 = Color32::from_rgb(0xFF, 0x7B, 0x82);

/// Quantity colors stay fixed everywhere: PV amber (measured), SP blue (setpoint),
/// recipe profile purple (programmed), MV teal.
pub const PV_COLOR: Color32 = AMBER;
pub const SP_COLOR: Color32 = PLOT_BLUE;
pub const PROFILE_COLOR: Color32 = PURPLE;
pub const MV_COLOR: Color32 = TEAL;

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = INPUT;
    visuals.text_edit_bg_color = Some(INPUT);
    visuals.override_text_color = Some(TEXT);
    visuals.selection.bg_fill = SELECTION;
    visuals.selection.stroke = Stroke::new(1.0_f32, TEXT);
    visuals.window_stroke = Stroke::new(0.7_f32, BORDER);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.hyperlink_color = PLOT_BLUE;
    visuals.error_fg_color = ERROR;
    visuals.warn_fg_color = AMBER;
    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.bg_stroke = Stroke::new(0.7_f32, BORDER);
        widget.corner_radius = CornerRadius::same(6);
        widget.fg_stroke = Stroke::new(1.0_f32, TEXT);
    }
    visuals.widgets.inactive.bg_fill = BUTTON;
    visuals.widgets.inactive.weak_bg_fill = BUTTON;
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(58, 60, 69);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(58, 60, 69);
    visuals.widgets.active.bg_fill = SELECTION;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(0.6_f32, BORDER);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);
    ctx.set_visuals(visuals);
    ctx.global_style_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 4.0);
        style.spacing.button_padding = Vec2::new(10.0, 3.0);
        style.spacing.interact_size = Vec2::new(32.0, 24.0);
        for text in [TextStyle::Body, TextStyle::Button] {
            style.text_styles.insert(text, FontId::proportional(12.0));
        }
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(11.0));
        style
            .text_styles
            .insert(TextStyle::Heading, FontId::proportional(14.0));
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(11.5));
    });
    install_fonts(ctx);
}

/// Use installed platform fonts; no proprietary font is packaged.
fn install_fonts(ctx: &egui::Context) {
    let windir =
        || PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()));
    let latin: Vec<PathBuf> = if cfg!(target_os = "macos") {
        vec!["/System/Library/Fonts/SFNS.ttf".into()]
    } else if cfg!(windows) {
        vec![windir().join("Fonts/segoeui.ttf")]
    } else {
        vec![
            "/usr/share/fonts/truetype/ubuntu/Ubuntu[wdth,wght].ttf".into(),
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf".into(),
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".into(),
        ]
    };
    // Japanese fallback so recipe and folder names never render as boxes.
    let cjk: Vec<PathBuf> = if cfg!(target_os = "macos") {
        vec![
            "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc".into(),
            "/System/Library/Fonts/ヒラギノ丸ゴ ProN W4.ttc".into(),
            "/System/Library/Fonts/Hiragino Sans GB.ttc".into(),
        ]
    } else if cfg!(windows) {
        vec![
            windir().join("Fonts/YuGothR.ttc"),
            windir().join("Fonts/meiryo.ttc"),
        ]
    } else {
        vec![
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".into(),
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc".into(),
            "/usr/share/fonts/truetype/takao-gothic/TakaoPGothic.ttf".into(),
            "/usr/share/fonts/truetype/vlgothic/VL-PGothic-Regular.ttf".into(),
        ]
    };
    let read = |list: &[PathBuf]| list.iter().find_map(|p| std::fs::read(p).ok());
    let mut fonts = egui::FontDefinitions::default();
    if let Some(data) = read(&latin) {
        fonts.font_data.insert(
            "platform".into(),
            Arc::new(egui::FontData::from_owned(data)),
        );
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "platform".into());
    }
    if let Some(data) = read(&cjk) {
        fonts
            .font_data
            .insert("cjk".into(), Arc::new(egui::FontData::from_owned(data)));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push("cjk".into());
        }
    }
    ctx.set_fonts(fonts);
}

/// A raised card with the family radius and border.
pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(0.7_f32, BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(13.0).strong().color(TEXT));
}

/// A labelled filled badge with white text.
pub fn badge(ui: &mut egui::Ui, text: &str, fill: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .size(10.5)
                    .strong()
                    .color(Color32::WHITE),
            )
        })
        .response
}

pub fn primary_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE)).fill(PRIMARY)
}

pub fn stop_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE)).fill(STOP)
}
