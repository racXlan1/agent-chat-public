#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod core_client;
mod github;

use std::fs;
use std::sync::Arc;

use app::ChatDesktopApp;
use eframe::egui;

const MARKDOWN_BOLD_FAMILY: &str = "AgentChat Bold";

fn install_cjk_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "system_cjk".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                prop.insert(0, "system_cjk".to_owned());
                // Match the HTML's Latin metrics while retaining the system CJK fallback.
                if let Ok(bytes) = fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
                    fonts.font_data.insert(
                        "segoe_ui".to_owned(),
                        Arc::new(egui::FontData::from_owned(bytes)),
                    );
                    prop.insert(0, "segoe_ui".to_owned());
                }
            }
            if let Some(mono) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                mono.push("system_cjk".to_owned());
            }
            let bold_fonts = [
                r"C:\Windows\Fonts\msyhbd.ttc",
                "/System/Library/Fonts/ヒラギノ角ゴシック W6.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
            ];
            if let Some(bytes) = bold_fonts.iter().find_map(|path| fs::read(path).ok()) {
                let mut fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                fonts.font_data.insert(
                    "system_cjk_bold".into(),
                    Arc::new(egui::FontData::from_owned(bytes)),
                );
                fallback.insert(0, "system_cjk_bold".into());
                if let Ok(bytes) = fs::read(r"C:\Windows\Fonts\seguisb.ttf") {
                    fonts.font_data.insert(
                        "segoe_semibold".to_owned(),
                        Arc::new(egui::FontData::from_owned(bytes)),
                    );
                    fallback.insert(0, "segoe_semibold".to_owned());
                }
                fonts.families.insert(
                    egui::FontFamily::Name(MARKDOWN_BOLD_FAMILY.into()),
                    fallback,
                );
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_decorations(false)
            .with_title("AgentChat · 人与多角色 AI 协同群聊")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([860.0, 540.0]),
        ..Default::default()
    };

    eframe::run_native(
        "AgentChat",
        options,
        Box::new(|cc| {
            install_cjk_fonts(&cc.egui_ctx);
            Ok(Box::new(ChatDesktopApp::new(cc)))
        }),
    )
}
