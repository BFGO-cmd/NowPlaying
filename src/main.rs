#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod media;
mod theme;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, CursorIcon, FontData, FontDefinitions,
    FontFamily, FontId, Pos2, Rect, ResizeDirection, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Vec2, ViewportCommand, WindowLevel,
};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use audio::{AudioLevels, spawn_audio_meter};
use media::{MediaSnapshot, MediaState, PlaybackStatus, spawn_media_watcher};
use theme::WidgetTheme;
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

const NORMAL_SIZE: [f32; 2] = [368.0, 114.0];
const COMPACT_SIZE: [f32; 2] = [284.0, 72.0];
const MIN_SIZE: [f32; 2] = [240.0, 64.0];
const MAX_SIZE: [f32; 2] = [760.0, 260.0];

struct TrayState {
    _tray: TrayIcon,
    toggle_visible_id: MenuId,
    always_on_top_item: CheckMenuItem,
    compact_item: CheckMenuItem,
    quit_id: MenuId,
}

struct NowPlayingApp {
    media_state: Arc<Mutex<MediaState>>,
    audio_levels: Arc<Mutex<AudioLevels>>,
    current_theme: WidgetTheme,
    target_theme: WidgetTheme,
    cover_texture: Option<TextureHandle>,
    loaded_cover_id: u64,
    always_on_top: bool,
    compact_mode: bool,
    visible: bool,
    startup_frames: u8,
    tray: Option<TrayState>,
}

impl NowPlayingApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_system_fonts(&cc.egui_ctx);

        let media_state = spawn_media_watcher();
        let audio_levels = spawn_audio_meter();
        let tray = create_tray_icon();

        Self {
            media_state,
            audio_levels,
            current_theme: WidgetTheme::default(),
            target_theme: WidgetTheme::default(),
            cover_texture: None,
            loaded_cover_id: 0,
            always_on_top: true,
            compact_mode: false,
            visible: true,
            startup_frames: 0,
            tray,
        }
    }

    fn toggle_always_on_top(&mut self, ctx: &egui::Context) {
        self.always_on_top = !self.always_on_top;
        let level = if self.always_on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        };
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
        if let Some(ref tray) = self.tray {
            tray.always_on_top_item.set_checked(self.always_on_top);
        }
    }

    fn toggle_compact_mode(&mut self, ctx: &egui::Context) {
        self.compact_mode = !self.compact_mode;
        let size = if self.compact_mode {
            COMPACT_SIZE
        } else {
            NORMAL_SIZE
        };
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::from(size)));
        if let Some(ref tray) = self.tray {
            tray.compact_item.set_checked(self.compact_mode);
        }
    }

    fn set_visible(&mut self, ctx: &egui::Context, visible: bool) {
        self.visible = visible;
        ctx.send_viewport_cmd(ViewportCommand::Visible(visible));
        if visible {
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        } else {
            trim_working_set();
        }
    }

    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let next = !self.visible;
                self.set_visible(ctx, next);
            }
        }

        let Some(ref tray) = self.tray else {
            return;
        };

        let toggle_vis_id = tray.toggle_visible_id.clone();
        let aot_id = tray.always_on_top_item.id().clone();
        let compact_id = tray.compact_item.id().clone();
        let quit_id = tray.quit_id.clone();

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == toggle_vis_id {
                let next = !self.visible;
                self.set_visible(ctx, next);
            } else if event.id == aot_id {
                self.toggle_always_on_top(ctx);
            } else if event.id == compact_id {
                self.toggle_compact_mode(ctx);
            } else if event.id == quit_id {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    fn sync_cover_and_theme(
        &mut self,
        ctx: &egui::Context,
        info: &MediaSnapshot,
        pending_cover: Option<Vec<u8>>,
    ) {
        if info.cover_id == self.loaded_cover_id && pending_cover.is_none() {
            return;
        }
        self.loaded_cover_id = info.cover_id;

        if let Some(bytes) = pending_cover {
            if let Ok(img) = image::load_from_memory(&bytes) {
                self.target_theme = WidgetTheme::from_image(&img);

                let mut thumb = img
                    .resize_to_fill(128, 128, image::imageops::FilterType::CatmullRom)
                    .to_rgba8();
                apply_rounded_corners(&mut thumb, 17.6);
                let size = [thumb.width() as usize, thumb.height() as usize];
                let color_image = ColorImage::from_rgba_unmultiplied(size, thumb.as_raw());
                self.cover_texture = Some(ctx.load_texture(
                    "album_cover",
                    color_image,
                    TextureOptions::LINEAR,
                ));
                drop(bytes);
                trim_working_set();
                return;
            }
        }

        self.cover_texture = None;
        self.target_theme = WidgetTheme::default();
        trim_working_set();
    }
}

impl eframe::App for NowPlayingApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_tray_events(ctx);

        let (info, pending_cover) = self
            .media_state
            .lock()
            .map(|mut g| g.take_for_ui())
            .unwrap_or_default();

        let levels = self
            .audio_levels
            .lock()
            .map(|g| g.bands)
            .unwrap_or([0.0; 3]);

        self.sync_cover_and_theme(ctx, &info, pending_cover);

        if self.startup_frames < 5 {
            self.startup_frames += 1;
            if self.startup_frames == 5 {
                trim_working_set();
            }
        }

        // Smooth theme interpolation
        let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.1);
        let lerp_speed = 1.0 - (-7.5 * dt).exp();
        self.current_theme = self.current_theme.lerp(&self.target_theme, lerp_speed);

        let theme = self.current_theme;
        let time = ctx.input(|i| i.time);

        // 30fps while playing is smooth for the equalizer & timer while halving CPU/GPU wakeups
        if self.visible && (info.status == PlaybackStatus::Playing || levels[0] > 0.01) {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let full_rect = ui.max_rect();
                let card_rect = full_rect.shrink(2.0);
                let radius = CornerRadius::same(16);

                // Native Windows edge/corner resize handling for borderless window
                let resize_dir = detect_resize_direction(ctx, full_rect, 7.0);
                if let Some(dir) = resize_dir {
                    ctx.set_cursor_icon(resize_cursor_icon(dir));
                    if ctx.input(|i| i.pointer.primary_pressed()) {
                        ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
                    }
                }

                // Background drag area (only when not resizing an edge/corner)
                let bg_resp = ui.interact(
                    card_rect,
                    ui.id().with("drag_bg"),
                    Sense::click_and_drag(),
                );
                if resize_dir.is_none() && bg_resp.drag_started_by(egui::PointerButton::Primary) {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }

                // Auto-detect compact layout when user resizes window vertically
                let is_compact = card_rect.height() < 86.0;
                if self.compact_mode != is_compact {
                    self.compact_mode = is_compact;
                    if let Some(ref tray) = self.tray {
                        tray.compact_item.set_checked(is_compact);
                    }
                }

                // Right-click context menu on the widget
                bg_resp.context_menu(|ui| {
                    if ui
                        .checkbox(&mut self.always_on_top.clone(), "Поверх всех окон")
                        .clicked()
                    {
                        self.toggle_always_on_top(ctx);
                        ui.close_menu();
                    }
                    if ui
                        .checkbox(&mut self.compact_mode.clone(), "Компактный режим")
                        .clicked()
                    {
                        self.toggle_compact_mode(ctx);
                        ui.close_menu();
                    }
                    ui.separator();
                    if self.tray.is_some() && ui.button("Скрыть в трей").clicked() {
                        self.set_visible(ctx, false);
                        ui.close_menu();
                    }
                    if ui.button("Выход").clicked() {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                        ui.close_menu();
                    }
                });

                let pad = if is_compact {
                    (card_rect.height() * 0.14).clamp(8.0, 12.0)
                } else {
                    (card_rect.height() * 0.12).clamp(12.0, 20.0)
                };
                let cover_side = (card_rect.height() - pad * 2.0)
                    .min(card_rect.width() * 0.36)
                    .max(40.0);
                let cover_rect = Rect::from_min_size(
                    Pos2::new(
                        card_rect.min.x + pad,
                        card_rect.center().y - cover_side * 0.5,
                    ),
                    Vec2::splat(cover_side),
                );

                // Paint rounded adaptive matte card background
                let painter = ui.painter();
                painter.rect_filled(card_rect, radius, theme.bg_primary);

                // Background playback progress fill (clipped cleanly to card's rounded shape)
                let cur_pos = info.estimated_position_secs();
                let progress_ratio = if info.duration_secs > 0.0 {
                    (cur_pos / info.duration_secs).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                if progress_ratio > 0.002 {
                    let fill_x = card_rect.min.x + card_rect.width() * progress_ratio;
                    let clip = Rect::from_min_max(
                        card_rect.min,
                        Pos2::new(fill_x, card_rect.max.y),
                    );
                    painter
                        .with_clip_rect(clip)
                        .rect_filled(card_rect, radius, theme.bg_secondary);

                    if progress_ratio > 0.02 && progress_ratio < 0.985 {
                        painter.line_segment(
                            [
                                Pos2::new(fill_x, card_rect.min.y + 1.5),
                                Pos2::new(fill_x, card_rect.max.y - 1.5),
                            ],
                            Stroke::new(1.0_f32, theme.border),
                        );
                    }
                }

                // Crisp matte border
                painter.rect_stroke(
                    card_rect,
                    radius,
                    Stroke::new(1.5_f32, theme.border),
                    StrokeKind::Inside,
                );

                // Draw album cover or placeholder
                paint_cover(painter, cover_rect, self.cover_texture.as_ref(), &theme);

                // Content area to the right of the cover
                let content_left = cover_rect.max.x + pad * 0.9;
                let content_right = card_rect.max.x - pad;
                let content_width = (content_right - content_left).max(40.0);

                let is_hovered = ui.rect_contains_pointer(card_rect);

                // Top-right window controls (Pin, Compact, Close)
                let ctrl_size = 18.0;
                let ctrl_gap = 4.0;
                let close_rect = Rect::from_min_size(
                    Pos2::new(content_right - ctrl_size, card_rect.min.y + 8.0),
                    Vec2::splat(ctrl_size),
                );
                let compact_rect = Rect::from_min_size(
                    Pos2::new(close_rect.min.x - ctrl_gap - ctrl_size, close_rect.min.y),
                    Vec2::splat(ctrl_size),
                );
                let pin_rect = Rect::from_min_size(
                    Pos2::new(compact_rect.min.x - ctrl_gap - ctrl_size, close_rect.min.y),
                    Vec2::splat(ctrl_size),
                );

                if is_hovered || !self.always_on_top {
                    if draw_icon_button(ui, pin_rect, "pin_btn", &theme, self.always_on_top, |p, r, c| {
                        paint_pin_icon(p, r, c, self.always_on_top);
                    })
                    .on_hover_text(if self.always_on_top {
                        "Поверх всех окон (вкл)"
                    } else {
                        "Поверх всех окон (выкл)"
                    })
                    .clicked()
                    {
                        self.toggle_always_on_top(ctx);
                    }
                }

                if is_hovered {
                    if draw_icon_button(ui, compact_rect, "compact_btn", &theme, false, |p, r, c| {
                        paint_compact_icon(p, r, c, self.compact_mode);
                    })
                    .on_hover_text(if self.compact_mode {
                        "Развернуть виджет"
                    } else {
                        "Компактный режим"
                    })
                    .clicked()
                    {
                        self.toggle_compact_mode(ctx);
                    }

                    if draw_icon_button(ui, close_rect, "close_btn", &theme, false, |p, r, c| {
                        paint_close_icon(p, r, c);
                    })
                    .on_hover_text("Закрыть")
                    .clicked()
                    {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                }

                let title_text = if info.has_session && !info.title.is_empty() {
                    info.title.as_str()
                } else {
                    "Ничего не играет"
                };

                let artist_text = if info.has_session && !info.artist.is_empty() {
                    info.artist.as_str()
                } else if info.has_session {
                    "Неизвестный исполнитель"
                } else {
                    "Запустите музыку в любом плеере"
                };

                if is_compact {
                    // Compact layout: vertically centered Title + Artist
                    let title_size = (card_rect.height() * 0.21).clamp(13.0, 16.0);
                    let artist_size = (card_rect.height() * 0.17).clamp(11.0, 13.0);
                    let mid_y = card_rect.center().y;

                    paint_clipped_text(
                        ui,
                        Pos2::new(content_left, mid_y - title_size - 2.0),
                        content_width,
                        title_text,
                        FontId::proportional(title_size),
                        theme.text_primary,
                        time,
                    );
                    paint_clipped_text(
                        ui,
                        Pos2::new(content_left, mid_y + 2.0),
                        content_width,
                        artist_text,
                        FontId::proportional(artist_size),
                        theme.text_secondary,
                        0.0,
                    );
                } else {
                    // Normal responsive layout scaled smoothly to window height
                    let scale = (card_rect.height() / 114.0).clamp(0.88, 1.55);
                    let badge_font = 9.5 * scale;
                    let title_font = 15.5 * scale;
                    let artist_font = 12.5 * scale;
                    let time_font = 10.0 * scale;

                    // 1. Header badge: real-time 3-band WASAPI audio meter + status label
                    let header_y = card_rect.min.y + pad;
                    let meter_bands = if info.status == PlaybackStatus::Playing {
                        levels
                    } else {
                        [0.0; 3]
                    };
                    let eq_h = 10.5 * scale;
                    paint_equalizer(
                        painter,
                        Pos2::new(content_left, header_y),
                        theme.accent,
                        meter_bands,
                        scale,
                    );
                    let status_label = match info.status {
                        PlaybackStatus::Playing => "СЕЙЧАС ИГРАЕТ",
                        PlaybackStatus::Paused => "НА ПАУЗЕ",
                        _ => "ОЖИДАНИЕ",
                    };
                    painter.text(
                        Pos2::new(content_left + 16.0 * scale, header_y + eq_h * 0.52),
                        Align2::LEFT_CENTER,
                        status_label,
                        FontId::proportional(badge_font),
                        theme.accent,
                    );

                    // 2. Track title & artist vertically balanced between header and progress bar
                    let bar_y = card_rect.max.y - pad - time_font - 4.0;
                    let text_band_top = header_y + eq_h + 4.0 * scale;
                    let text_band_mid = (text_band_top + bar_y - 6.0) * 0.5;
                    let title_y = (text_band_mid - title_font - 1.5).max(text_band_top);
                    let artist_y = title_y + title_font + 3.5 * scale;

                    paint_clipped_text(
                        ui,
                        Pos2::new(content_left, title_y),
                        content_width,
                        title_text,
                        FontId::proportional(title_font),
                        theme.text_primary,
                        time,
                    );

                    paint_clipped_text(
                        ui,
                        Pos2::new(content_left, artist_y),
                        content_width,
                        artist_text,
                        FontId::proportional(artist_font),
                        theme.text_secondary,
                        0.0,
                    );

                    // 3. Full-width progress bar + accurate playback time
                    let bar_half_h = (2.0 * scale).clamp(2.0, 3.5);
                    let bar_r = CornerRadius::same(bar_half_h.round() as u8);
                    let prog_rect = Rect::from_min_max(
                        Pos2::new(content_left, bar_y - bar_half_h),
                        Pos2::new(content_right, bar_y + bar_half_h),
                    );
                    painter.rect_filled(prog_rect, bar_r, theme.progress_track);

                    let time_y = bar_y + bar_half_h + time_font * 0.65 + 2.0;
                    if info.duration_secs > 0.0 {
                        if progress_ratio > 0.003 {
                            let fill_rect = Rect::from_min_max(
                                prog_rect.min,
                                Pos2::new(
                                    prog_rect.min.x + prog_rect.width() * progress_ratio,
                                    prog_rect.max.y,
                                ),
                            );
                            painter.rect_filled(fill_rect, bar_r, theme.accent);
                        }

                        painter.text(
                            Pos2::new(content_left, time_y),
                            Align2::LEFT_CENTER,
                            format_time(cur_pos),
                            FontId::proportional(time_font),
                            theme.text_secondary,
                        );
                        painter.text(
                            Pos2::new(content_right, time_y),
                            Align2::RIGHT_CENTER,
                            format_time(info.duration_secs),
                            FontId::proportional(time_font),
                            theme.text_secondary,
                        );
                    } else if cur_pos > 0.0 {
                        painter.text(
                            Pos2::new(content_left, time_y),
                            Align2::LEFT_CENTER,
                            format_time(cur_pos),
                            FontId::proportional(time_font),
                            theme.text_secondary,
                        );
                    }
                }
            });
    }
}

fn paint_cover(
    painter: &egui::Painter,
    rect: Rect,
    texture: Option<&TextureHandle>,
    theme: &WidgetTheme,
) {
    let radius = CornerRadius::same((rect.width() * 0.1375).round().clamp(6.0, 24.0) as u8);
    painter.rect_filled(
        rect.translate(Vec2::new(0.0, 2.0)),
        radius,
        Color32::from_rgba_unmultiplied(0, 0, 0, 70),
    );

    if let Some(tex) = texture {
        let uv = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0));
        painter.image(tex.id(), rect, uv, Color32::WHITE);
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, theme.border),
            StrokeKind::Inside,
        );
    } else {
        painter.rect_filled(rect, radius, theme.button_bg);
        painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, theme.border), StrokeKind::Inside);
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "♪",
            FontId::proportional(rect.height() * 0.42),
            theme.accent,
        );
    }
}

/// Applies an anti-aliased rounded-rectangle SDF mask to the album cover RGBA buffer.
fn apply_rounded_corners(img: &mut image::RgbaImage, radius: f32) {
    let (w, h) = img.dimensions();
    let half_w = w as f32 * 0.5;
    let half_h = h as f32 * 0.5;
    let inner_w = (half_w - radius).max(0.0);
    let inner_h = (half_h - radius).max(0.0);

    for y in 0..h {
        let py = (y as f32 + 0.5 - half_h).abs();
        for x in 0..w {
            let px = (x as f32 + 0.5 - half_w).abs();
            let qx = (px - inner_w).max(0.0);
            let qy = (py - inner_h).max(0.0);
            let dist = (qx * qx + qy * qy).sqrt() - radius;
            if dist > -0.5 {
                let coverage = (0.5 - dist).clamp(0.0, 1.0);
                let pixel = img.get_pixel_mut(x, y);
                pixel[3] = ((pixel[3] as f32) * coverage).round() as u8;
            }
        }
    }
}

fn paint_clipped_text(
    ui: &egui::Ui,
    pos: Pos2,
    max_width: f32,
    text: &str,
    font_id: FontId,
    color: Color32,
    time: f64,
) {
    let galley = ui.fonts(|f| f.layout_no_wrap(text.to_string(), font_id, color));
    let text_w = galley.size().x;
    let clip_rect = Rect::from_min_size(pos, Vec2::new(max_width, galley.size().y + 4.0));
    let clipped_painter = ui.painter().with_clip_rect(clip_rect);

    let offset_x = if text_w > max_width && time > 0.0 {
        let overflow = text_w - max_width + 8.0;
        let speed = 26.0;
        let pause = 2.0;
        let travel = overflow / speed;
        let cycle = (travel + pause) * 2.0;
        let t = (time as f32) % cycle;
        if t < pause {
            0.0
        } else if t < pause + travel {
            (t - pause) * speed
        } else if t < pause * 2.0 + travel {
            overflow
        } else {
            overflow - (t - pause * 2.0 - travel) * speed
        }
    } else {
        0.0
    };

    clipped_painter.galley(Pos2::new(pos.x - offset_x, pos.y), galley, color);
}

fn paint_equalizer(
    painter: &egui::Painter,
    origin: Pos2,
    color: Color32,
    bands: [f32; 3],
    scale: f32,
) {
    let bar_w = 2.4 * scale;
    let gap = 1.8 * scale;
    let min_h = 2.0 * scale;
    let max_h = 10.5 * scale;

    for (i, &level) in bands.iter().enumerate() {
        let h = min_h + level.clamp(0.0, 1.0) * (max_h - min_h);
        let x = origin.x + i as f32 * (bar_w + gap);
        let rect = Rect::from_min_max(
            Pos2::new(x, origin.y + max_h - h),
            Pos2::new(x + bar_w, origin.y + max_h),
        );
        painter.rect_filled(rect, CornerRadius::same(1), color);
    }
}

fn detect_resize_direction(
    ctx: &egui::Context,
    rect: Rect,
    margin: f32,
) -> Option<ResizeDirection> {
    let pos = ctx.input(|i| i.pointer.hover_pos())?;
    let left = pos.x <= rect.min.x + margin;
    let right = pos.x >= rect.max.x - margin;
    let top = pos.y <= rect.min.y + margin;
    let bottom = pos.y >= rect.max.y - margin;

    match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeDirection::NorthWest),
        (_, true, true, _) => Some(ResizeDirection::NorthEast),
        (true, _, _, true) => Some(ResizeDirection::SouthWest),
        (_, true, _, true) => Some(ResizeDirection::SouthEast),
        (true, _, _, _) => Some(ResizeDirection::West),
        (_, true, _, _) => Some(ResizeDirection::East),
        (_, _, true, _) => Some(ResizeDirection::North),
        (_, _, _, true) => Some(ResizeDirection::South),
        _ => None,
    }
}

fn resize_cursor_icon(dir: ResizeDirection) -> CursorIcon {
    match dir {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::East | ResizeDirection::West => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
    }
}

fn draw_icon_button(
    ui: &egui::Ui,
    rect: Rect,
    id_salt: &str,
    theme: &WidgetTheme,
    active: bool,
    paint_icon: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    let resp = ui.interact(rect, ui.id().with(id_salt), Sense::click());
    let bg = if resp.hovered() {
        theme.button_hover
    } else {
        theme.button_bg
    };
    let icon_color = if active {
        theme.accent
    } else {
        theme.text_primary
    };
    let painter = ui.painter();
    painter.circle_filled(rect.center(), rect.width() * 0.5, bg);
    paint_icon(painter, rect.shrink(rect.width() * 0.26), icon_color);
    resp
}

fn paint_close_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.5_f32, color);
    painter.line_segment([rect.left_top(), rect.right_bottom()], stroke);
    painter.line_segment([rect.right_top(), rect.left_bottom()], stroke);
}

fn paint_pin_icon(painter: &egui::Painter, rect: Rect, color: Color32, pinned: bool) {
    let c = rect.center();
    let r = rect.width() * 0.34;
    if pinned {
        painter.circle_filled(c, r, color);
    } else {
        painter.circle_stroke(c, r, Stroke::new(1.4_f32, color));
    }
}

fn paint_compact_icon(painter: &egui::Painter, rect: Rect, color: Color32, compact: bool) {
    let stroke = Stroke::new(1.5_f32, color);
    let y = rect.center().y;
    painter.line_segment([Pos2::new(rect.min.x, y), Pos2::new(rect.max.x, y)], stroke);
    if compact {
        let x = rect.center().x;
        painter.line_segment([Pos2::new(x, rect.min.y), Pos2::new(x, rect.max.y)], stroke);
    }
}

fn format_time(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let m = total / 60;
    let s = total % 60;
    format!("{m}:{s:02}")
}

fn install_system_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::empty();
    let candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("windows_ui".to_owned(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .push("windows_ui".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("windows_ui".to_owned());
            break;
        }
    }
    ctx.set_fonts(fonts);
}

/// Asks Windows to reclaim unused pages after startup or album cover decoding.
fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

fn create_tray_icon() -> Option<TrayState> {
    let menu = Menu::new();
    let toggle_visible = MenuItem::new("Показать / Скрыть виджет", true, None);
    let always_on_top = CheckMenuItem::new("Поверх всех окон", true, true, None);
    let compact = CheckMenuItem::new("Компактный режим", true, false, None);
    let sep = PredefinedMenuItem::separator();
    let quit = MenuItem::new("Выход", true, None);

    menu.append(&toggle_visible).ok()?;
    menu.append(&always_on_top).ok()?;
    menu.append(&compact).ok()?;
    menu.append(&sep).ok()?;
    menu.append(&quit).ok()?;

    let icon = build_tray_rgba_icon()?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Сейчас играет")
        .with_icon(icon)
        .build()
        .ok()?;

    Some(TrayState {
        _tray: tray,
        toggle_visible_id: toggle_visible.id().clone(),
        always_on_top_item: always_on_top,
        compact_item: compact,
        quit_id: quit.id().clone(),
    })
}

/// Generates a clean 32x32 rounded indigo badge with a crisp white play triangle for the system tray.
fn build_tray_rgba_icon() -> Option<Icon> {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    let center = (size as f32 - 1.0) * 0.5;
    let radius = 14.5_f32;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = (y * size + x) * 4;

            if dist <= radius {
                let alpha = ((radius - dist).clamp(0.0, 1.0) * 255.0) as u8;
                let tx = x as f32 - 12.0;
                let ty = (y as f32 - center).abs();
                let in_play = tx >= 0.0 && tx <= 10.5 && ty <= (10.5 - tx) * 0.65;

                if in_play {
                    rgba[idx] = 255;
                    rgba[idx + 1] = 255;
                    rgba[idx + 2] = 255;
                    rgba[idx + 3] = 255;
                } else {
                    rgba[idx] = 88;
                    rgba[idx + 1] = 140;
                    rgba[idx + 2] = 255;
                    rgba[idx + 3] = alpha;
                }
            }
        }
    }

    Icon::from_rgba(rgba, size as u32, size as u32).ok()
}

fn main() -> eframe::Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_title("Сейчас играет")
        .with_inner_size(NORMAL_SIZE)
        .with_min_inner_size(MIN_SIZE)
        .with_max_inner_size(MAX_SIZE)
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(true)
        .with_window_level(WindowLevel::AlwaysOnTop);

    let options = eframe::NativeOptions {
        viewport,
        depth_buffer: 0,
        stencil_buffer: 0,
        multisampling: 0,
        ..Default::default()
    };

    eframe::run_native(
        "Сейчас играет",
        options,
        Box::new(|cc| Ok(Box::new(NowPlayingApp::new(cc)))),
    )
}
