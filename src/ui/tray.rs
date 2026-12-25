use super::gdiplus::{render_rgba_icon, BoxRect, Canvas};
use super::pill::device_icon_visual_bounds;
use super::theme::{is_taskbar_light_theme, Palette};
use crate::config::{AppConfig, CapsuleAnchor, DeviceSortOrder, DisplayMode};
use crate::i18n::{Lang, LanguagePref};
use crate::model::{ChargeState, DeviceKind, DeviceSnapshot, ReadStatus};
use std::ffi::OsStr;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconGetRect, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_STATE,
    NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIS_HIDDEN, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, SetForegroundWindow,
    TrackPopupMenuEx, HICON, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    SM_CXSMICON, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
};

pub const TRAY_ICON_ID: u32 = 1;

pub const CMD_OPEN_FLYOUT: u32 = 1001;
pub const CMD_REFRESH_NOW: u32 = 1002;
pub const CMD_RELOAD_CONFIG: u32 = 1003;
pub const CMD_CHECK_OR_APPLY_UPDATE: u32 = 1004;
pub const CMD_INTERVAL_60: u32 = 1011;
pub const CMD_INTERVAL_30: u32 = 1012;
pub const CMD_INTERVAL_300: u32 = 1013;
pub const CMD_LANG_AUTO: u32 = 1015;
pub const CMD_LANG_EN: u32 = 1016;
pub const CMD_LANG_ZH: u32 = 1017;
pub const CMD_MODE_CAPSULE_TRAY: u32 = 1018;
pub const CMD_MODE_TRAY: u32 = 1019;
pub const CMD_MODE_CAPSULE_LEFT: u32 = 1025;
pub const CMD_SORT_CATEGORY: u32 = 1027;
pub const CMD_SORT_LOWEST: u32 = 1028;
pub const CMD_TOGGLE_NOTIFY: u32 = 1020;
pub const CMD_TOGGLE_AUTOSTART: u32 = 1021;
pub const CMD_TOGGLE_PAUSE_FULLSCREEN: u32 = 1022;
pub const CMD_TOGGLE_BLUETOOTH: u32 = 1023;
pub const CMD_TOGGLE_AUTO_UPDATE: u32 = 1024;
pub const CMD_REQUEST_DEVICE: u32 = 1029;
pub const CMD_SET_BACKGROUND: u32 = 1030;
pub const CMD_CLEAR_BACKGROUND: u32 = 1031;
pub const CMD_EXIT: u32 = 1099;

#[derive(PartialEq, Eq)]
struct TrayDeviceKey {
    id: String,
    percent: Option<u8>,
    charge: ChargeState,
    is_live: bool,
    last_good: Option<u8>,
}

#[derive(PartialEq, Eq)]
struct TrayRenderKey {
    dpi: u32,
    light_taskbar: bool,
    lang: Lang,
    items: Vec<TrayDeviceKey>,
}

impl TrayRenderKey {
    fn build(snapshots: &[DeviceSnapshot], dpi: u32, light_taskbar: bool, lang: Lang) -> Self {
        let items = snapshots
            .iter()
            .take(4)
            .map(|snap| TrayDeviceKey {
                id: snap.id.clone(),
                percent: snap.reading.percent,
                charge: snap.reading.charge,
                is_live: snap.is_live(),
                last_good: snap.last_good_percent,
            })
            .collect();
        Self {
            dpi,
            light_taskbar,
            lang,
            items,
        }
    }
}

pub struct TrayIcon {
    hwnd: HWND,
    callback_msg: u32,
    slots: Vec<TraySlot>,
    ephemeral_notify: bool,
    ephemeral_icon: HICON,
}

struct TraySlot {
    id: u32,
    hicon: HICON,
    added: bool,
    last_key: Option<TrayRenderKey>,
}

const MAX_TRAY_ICONS: usize = 4;

impl TrayIcon {
    pub fn new(hwnd: HWND, callback_msg: u32) -> Self {
        Self {
            hwnd,
            callback_msg,
            slots: Vec::new(),
            ephemeral_notify: false,
            ephemeral_icon: null_mut(),
        }
    }

    pub fn add_or_update(&mut self, snapshots: &[DeviceSnapshot], dpi: u32, lang: Lang) {
        if self.ephemeral_notify {
            self.remove_ephemeral();
        }
        let light_taskbar = is_taskbar_light_theme();
        let icon_size = unsafe {
            let sm = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
            if sm > 0 {
                sm
            } else {
                24
            }
        };
        let one_per_device = !snapshots.is_empty();
        let desired_count = if one_per_device {
            snapshots.len().min(MAX_TRAY_ICONS)
        } else {
            1
        };
        for index in 0..desired_count {
            let id = TRAY_ICON_ID + index as u32;
            let slice: &[DeviceSnapshot] = if one_per_device {
                std::slice::from_ref(&snapshots[index])
            } else {
                &[]
            };
            let key = TrayRenderKey::build(slice, dpi, light_taskbar, lang);
            let slot_index =
                if let Some(existing) = self.slots.iter().position(|slot| slot.id == id) {
                    if self.slots[existing].added
                        && self.slots[existing].last_key.as_ref() == Some(&key)
                    {
                        continue;
                    }
                    existing
                } else {
                    self.slots.push(TraySlot {
                        id,
                        hicon: null_mut(),
                        added: false,
                        last_key: None,
                    });
                    self.slots.len() - 1
                };

            let new_icon = render_tray_hicon(slice, icon_size, light_taskbar);
            let tip = build_tooltip(slice, lang);
            let slot = &mut self.slots[slot_index];
            unsafe {
                let mut nid: NOTIFYICONDATAW = zeroed();
                nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = self.hwnd;
                nid.uID = id;
                nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_STATE;
                nid.dwState = 0;
                nid.dwStateMask = NIS_HIDDEN;
                nid.uCallbackMessage = self.callback_msg;
                nid.hIcon = new_icon.unwrap_or(slot.hicon);
                write_wide_fixed(&mut nid.szTip, &tip);

                let modified = slot.added && Shell_NotifyIconW(NIM_MODIFY, &nid) != 0;
                if !modified && Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
                    slot.added = true;
                }

                if let Some(created) = new_icon {
                    if !slot.hicon.is_null() {
                        DestroyIcon(slot.hicon);
                    }
                    slot.hicon = created;
                }
                if slot.added {
                    slot.last_key = Some(key);
                }
            }
        }

        let first_kept = TRAY_ICON_ID;
        let after_last_kept = TRAY_ICON_ID + desired_count as u32;
        let mut index = 0;
        while index < self.slots.len() {
            if self.slots[index].id < first_kept || self.slots[index].id >= after_last_kept {
                let mut slot = self.slots.remove(index);
                unsafe {
                    if slot.added {
                        let mut nid: NOTIFYICONDATAW = zeroed();
                        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
                        nid.hWnd = self.hwnd;
                        nid.uID = slot.id;
                        Shell_NotifyIconW(NIM_DELETE, &nid);
                    }
                    if !slot.hicon.is_null() {
                        DestroyIcon(slot.hicon);
                        slot.hicon = null_mut();
                    }
                }
            } else {
                index += 1;
            }
        }
        self.slots.sort_by_key(|slot| slot.id);
    }

    pub fn recreate(&mut self, snapshots: &[DeviceSnapshot], dpi: u32, lang: Lang) {
        unsafe {
            if !self.ephemeral_icon.is_null() {
                DestroyIcon(self.ephemeral_icon);
                self.ephemeral_icon = null_mut();
            }
        }
        self.ephemeral_notify = false;
        for slot in &mut self.slots {
            slot.added = false;
            slot.last_key = None;
        }
        self.add_or_update(snapshots, dpi, lang);
    }

    pub fn show_notification(&mut self, title: &str, body: &str, critical: bool) -> bool {
        unsafe {
            let Some(active_id) = self
                .slots
                .iter()
                .find(|slot| slot.added)
                .map(|slot| slot.id)
            else {
                if self.ephemeral_icon.is_null() {
                    if let Some(icon) = render_tray_hicon(&[], 24, is_taskbar_light_theme()) {
                        self.ephemeral_icon = icon;
                    }
                }
                let mut nid: NOTIFYICONDATAW = zeroed();
                nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = self.hwnd;
                nid.uID = TRAY_ICON_ID;
                nid.dwInfoFlags = if critical { NIIF_WARNING } else { NIIF_INFO };
                write_wide_fixed(&mut nid.szInfoTitle, title);
                write_wide_fixed(&mut nid.szInfo, body);
                nid.uFlags = NIF_ICON | NIF_INFO | NIF_STATE;
                nid.hIcon = self.ephemeral_icon;
                nid.dwState = NIS_HIDDEN;
                nid.dwStateMask = NIS_HIDDEN;
                if self.ephemeral_notify {
                    Shell_NotifyIconW(NIM_MODIFY, &nid);
                } else if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
                    self.ephemeral_notify = true;
                }
                return self.ephemeral_notify;
            };
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = active_id;
            nid.dwInfoFlags = if critical { NIIF_WARNING } else { NIIF_INFO };
            write_wide_fixed(&mut nid.szInfoTitle, title);
            write_wide_fixed(&mut nid.szInfo, body);
            nid.uFlags = NIF_INFO;
            Shell_NotifyIconW(NIM_MODIFY, &nid);
            false
        }
    }

    pub fn cleanup_ephemeral(&mut self) {
        if self.ephemeral_notify {
            self.remove_ephemeral();
        }
    }

    pub fn anchor_rect(&self) -> Option<RECT> {
        unsafe {
            let mut id: NOTIFYICONIDENTIFIER = zeroed();
            id.cbSize = size_of::<NOTIFYICONIDENTIFIER>() as u32;
            id.hWnd = self.hwnd;
            id.uID = self
                .slots
                .iter()
                .filter(|slot| slot.added)
                .map(|slot| slot.id)
                .min()
                .unwrap_or(TRAY_ICON_ID);
            let mut rect: RECT = zeroed();
            if Shell_NotifyIconGetRect(&id, &mut rect) == 0 {
                Some(rect)
            } else {
                None
            }
        }
    }

    pub fn show_context_menu(
        &self,
        config: &AppConfig,
        autostart_on: bool,
        lang: Lang,
        available_update_tag: Option<&str>,
        anchor_top_y: Option<i32>,
    ) -> u32 {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return 0;
            }
            let interval_menu = CreatePopupMenu();
            let lang_menu = CreatePopupMenu();
            let mode_menu = CreatePopupMenu();
            let sort_menu = CreatePopupMenu();
            append_item(menu, CMD_OPEN_FLYOUT, lang.menu_open_panel(), false);
            append_item(menu, CMD_REFRESH_NOW, lang.menu_refresh(), false);
            append_item(menu, CMD_RELOAD_CONFIG, lang.menu_reload_config(), false);
            let update_label = lang.menu_check_updates(available_update_tag);
            append_item(menu, CMD_CHECK_OR_APPLY_UPDATE, &update_label, false);
            AppendMenuW(menu, MF_SEPARATOR, 0, null());

            if !mode_menu.is_null() {
                append_item(
                    mode_menu,
                    CMD_MODE_CAPSULE_TRAY,
                    lang.menu_mode_capsule_tray(),
                    config.display_mode == DisplayMode::Capsule
                        && config.capsule_anchor == CapsuleAnchor::TrayLeft,
                );
                append_item(
                    mode_menu,
                    CMD_MODE_CAPSULE_LEFT,
                    lang.menu_mode_capsule_left(),
                    config.display_mode == DisplayMode::Capsule
                        && config.capsule_anchor == CapsuleAnchor::TaskbarLeft,
                );
                append_item(
                    mode_menu,
                    CMD_MODE_TRAY,
                    lang.menu_mode_tray(),
                    config.display_mode == DisplayMode::TrayIcon,
                );
                let mode_label = to_wide(lang.menu_display_mode());
                AppendMenuW(menu, MF_POPUP, mode_menu as usize, mode_label.as_ptr());
            }

            if !sort_menu.is_null() {
                append_item(
                    sort_menu,
                    CMD_SORT_CATEGORY,
                    lang.menu_sort_category(),
                    config.sort_order == DeviceSortOrder::Category,
                );
                append_item(
                    sort_menu,
                    CMD_SORT_LOWEST,
                    lang.menu_sort_lowest(),
                    config.sort_order == DeviceSortOrder::LowestBattery,
                );
                let sort_label = to_wide(lang.menu_sort_order());
                AppendMenuW(menu, MF_POPUP, sort_menu as usize, sort_label.as_ptr());
            }

            if !interval_menu.is_null() {
                append_item(
                    interval_menu,
                    CMD_INTERVAL_30,
                    &lang.menu_interval_secs(30),
                    config.poll_interval_secs == 30,
                );
                append_item(
                    interval_menu,
                    CMD_INTERVAL_60,
                    &lang.menu_interval_secs(60),
                    config.poll_interval_secs == 60,
                );
                append_item(
                    interval_menu,
                    CMD_INTERVAL_300,
                    &lang.menu_interval_secs(300),
                    config.poll_interval_secs == 300,
                );
                let sub_label = to_wide(lang.menu_interval());
                AppendMenuW(menu, MF_POPUP, interval_menu as usize, sub_label.as_ptr());
            }

            append_item(menu, CMD_SET_BACKGROUND, lang.menu_set_background(), false);
            if config.flyout_background_image.is_some() {
                append_item(
                    menu,
                    CMD_CLEAR_BACKGROUND,
                    lang.menu_clear_background(),
                    false,
                );
            }

            if !lang_menu.is_null() {
                append_item(
                    lang_menu,
                    CMD_LANG_AUTO,
                    lang.menu_lang_auto(),
                    config.language == LanguagePref::Auto,
                );
                append_item(
                    lang_menu,
                    CMD_LANG_EN,
                    "English",
                    config.language == LanguagePref::En,
                );
                append_item(
                    lang_menu,
                    CMD_LANG_ZH,
                    "简体中文",
                    config.language == LanguagePref::Zh,
                );
                let lang_label = to_wide(lang.menu_language());
                AppendMenuW(menu, MF_POPUP, lang_menu as usize, lang_label.as_ptr());
            }

            append_item(
                menu,
                CMD_TOGGLE_BLUETOOTH,
                lang.menu_bluetooth(),
                config.monitor_bluetooth,
            );
            append_item(
                menu,
                CMD_TOGGLE_PAUSE_FULLSCREEN,
                lang.menu_pause_fullscreen(),
                config.pause_on_fullscreen,
            );
            append_item(
                menu,
                CMD_TOGGLE_AUTO_UPDATE,
                lang.menu_auto_check_updates(),
                config.auto_check_updates,
            );
            let notify_label = lang.menu_low_notify(config.low_battery_threshold);
            append_item(
                menu,
                CMD_TOGGLE_NOTIFY,
                &notify_label,
                config.low_battery_notify,
            );
            append_item(
                menu,
                CMD_TOGGLE_AUTOSTART,
                lang.menu_autostart(),
                autostart_on,
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            append_item(menu, CMD_REQUEST_DEVICE, lang.menu_request_device(), false);
            append_item(menu, CMD_EXIT, lang.menu_exit(), false);

            let mut pt: POINT = zeroed();
            GetCursorPos(&mut pt);
            let popup_y = anchor_top_y.map_or(pt.y, |top| pt.y.min(top));
            SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenuEx(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
                pt.x,
                popup_y,
                self.hwnd,
                null(),
            ) as u32;
            DestroyMenu(menu);
            cmd
        }
    }

    pub fn remove(&mut self) {
        unsafe {
            for slot in &mut self.slots {
                if slot.added {
                    let mut nid: NOTIFYICONDATAW = zeroed();
                    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
                    nid.hWnd = self.hwnd;
                    nid.uID = slot.id;
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                }
                if !slot.hicon.is_null() {
                    DestroyIcon(slot.hicon);
                    slot.hicon = null_mut();
                }
            }
        }
        self.slots.clear();
        self.remove_ephemeral();
    }

    fn remove_ephemeral(&mut self) {
        unsafe {
            if self.ephemeral_notify {
                let mut nid: NOTIFYICONDATAW = zeroed();
                nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = self.hwnd;
                nid.uID = TRAY_ICON_ID;
                Shell_NotifyIconW(NIM_DELETE, &nid);
                self.ephemeral_notify = false;
            }
            if !self.ephemeral_icon.is_null() {
                DestroyIcon(self.ephemeral_icon);
                self.ephemeral_icon = null_mut();
            }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
    }
}

fn render_tray_hicon(
    snapshots: &[DeviceSnapshot],
    icon_size: i32,
    light_taskbar: bool,
) -> Option<HICON> {
    let palette = if light_taskbar {
        Palette::light()
    } else {
        Palette::dark()
    };
    let track_bg = if light_taskbar {
        0x3018_181B
    } else {
        0x38FF_FFFF
    };
    let border_col = if light_taskbar {
        0xC827_272A
    } else {
        0xD8E4_E4E7
    };

    render_rgba_icon(icon_size, |canvas, dim| {
        if snapshots.is_empty() {
            draw_empty_battery_glyph(canvas, dim, border_col);
            return;
        }

        if snapshots.len() == 1 {
            draw_single_device_badge_glyph(canvas, dim, &snapshots[0], &palette, light_taskbar);
            return;
        }

        let count = snapshots.len().min(4);
        let margin_x = (dim * 0.08).max(1.0);
        let top_y = (dim * 0.14).max(2.0);
        let bottom_y = dim - (dim * 0.10).max(1.5);
        let bar_h = (bottom_y - top_y).max(8.0);
        let gap = (dim * 0.10).max(1.5);
        let total_w = dim - margin_x * 2.0 - gap * (count as f32 - 1.0);
        let bar_w = (total_w / count as f32).max(3.0);
        let radius = (bar_w * 0.30).min(2.6);
        let stroke = (dim * 0.055).max(1.0);

        for (idx, snap) in snapshots.iter().take(count).enumerate() {
            let x = margin_x + idx as f32 * (bar_w + gap);
            let cap_w = (bar_w * 0.46).max(2.0);
            let cap_h = (dim * 0.07).max(1.2);
            let cap_x = x + (bar_w - cap_w) * 0.5;
            canvas.fill_rounded_rect(cap_x, top_y - cap_h - 0.5, cap_w, cap_h, 0.8, border_col);
            canvas.fill_rounded_rect(x, top_y, bar_w, bar_h, radius, track_bg);

            let accent = palette.level_color(
                snap.reading.percent,
                snap.reading.charge,
                &snap.reading.status,
            );
            let inner_pad = (stroke * 0.85).max(1.0);
            if snap.is_live() {
                let pct = snap.reading.percent.unwrap_or(0) as f32 / 100.0;
                let avail_h = (bar_h - inner_pad * 2.0).max(2.0);
                let fill_h = (avail_h * pct).max(2.0);
                let fill_y = top_y + bar_h - inner_pad - fill_h;
                canvas.fill_rounded_rect(
                    x + inner_pad,
                    fill_y,
                    (bar_w - inner_pad * 2.0).max(1.5),
                    fill_h,
                    (radius * 0.6).max(0.8),
                    accent,
                );
            }

            let frame_color = if matches!(snap.reading.status, ReadStatus::Online)
                && snap.reading.percent.unwrap_or(100) <= 15
                && !matches!(snap.reading.charge, ChargeState::Charging)
            {
                palette.accent_low
            } else if matches!(snap.reading.charge, ChargeState::Charging) {
                palette.accent_charging
            } else {
                border_col
            };
            canvas.stroke_rounded_rect(
                BoxRect::new(x, top_y, bar_w, bar_h),
                radius,
                stroke,
                frame_color,
            );
        }
    })
}

fn draw_empty_battery_glyph(canvas: &Canvas, dim: f32, border_col: u32) {
    let bw = dim * 0.50;
    let bh = dim * 0.72;
    let bx = (dim - bw) * 0.5;
    let by = dim * 0.20;
    let stroke = (dim * 0.08).max(1.2);
    canvas.fill_rounded_rect(
        dim * 0.38,
        by - dim * 0.10,
        dim * 0.24,
        dim * 0.08,
        1.0,
        border_col,
    );
    canvas.stroke_rounded_rect(BoxRect::new(bx, by, bw, bh), dim * 0.12, stroke, border_col);
}

fn draw_single_device_badge_glyph(
    canvas: &Canvas,
    dim: f32,
    snap: &DeviceSnapshot,
    palette: &Palette,
    light_taskbar: bool,
) {
    let icon_sz = dim * 0.94;
    let badge_sz = dim * 0.42;
    let badge_inset = dim * 0.10;
    let (left, top, right, bottom) = device_icon_visual_bounds(snap.kind, 0.0, 0.0, icon_sz);
    let union_w = (right - left) + (badge_sz * 0.5 - badge_inset);
    let union_h = (bottom - top) + (badge_sz * 0.5 - badge_inset);
    let icon_x = (dim - union_w) * 0.5 - left;
    let icon_y = (dim - union_h) * 0.5 - top;
    let icon_col = if !snap.is_live() {
        if light_taskbar {
            0x6000_0000
        } else {
            0x66FF_FFFF
        }
    } else if light_taskbar {
        0xD018_181B
    } else {
        0xE6FF_FFFF
    };
    draw_tray_device_glyph(
        canvas,
        snap.kind,
        icon_x,
        icon_y,
        icon_sz,
        icon_col,
        palette.opaque_fallback_bg,
    );

    let badge_cx = icon_x + right - badge_inset;
    let badge_cy = icon_y + bottom - badge_inset;
    let badge_x = badge_cx - badge_sz * 0.5;
    let badge_y = badge_cy - badge_sz * 0.5;
    canvas.fill_ellipse(
        badge_x,
        badge_y,
        badge_sz,
        badge_sz,
        palette.opaque_fallback_bg,
    );

    let stroke = (dim * 0.09).max(1.2);
    let ring_rect = BoxRect::new(
        badge_x + stroke * 0.5,
        badge_y + stroke * 0.5,
        badge_sz - stroke,
        badge_sz - stroke,
    );
    let ring_track = if light_taskbar {
        0x5500_0000
    } else {
        0x66FF_FFFF
    };
    canvas.draw_arc(ring_rect, -90.0, 360.0, stroke, ring_track);

    if let Some(pct) = snap.display_percent() {
        let frac = (pct as f32 / 100.0).clamp(0.0, 1.0);
        let accent = palette.level_color(
            snap.reading.percent,
            snap.reading.charge,
            &snap.reading.status,
        );
        let fill_col = if snap.is_live() {
            accent
        } else if light_taskbar {
            0x4500_0000
        } else {
            0x48FF_FFFF
        };
        if frac > 0.0 {
            canvas.draw_arc(ring_rect, -90.0, 360.0 * frac, stroke, fill_col);
        }
    }

    if matches!(snap.reading.charge, ChargeState::Charging) {
        let bolt_sz = (dim * 0.16).max(2.6);
        canvas.draw_bolt_icon(
            badge_cx - bolt_sz * 0.5,
            badge_cy - bolt_sz * 0.5,
            bolt_sz,
            palette.accent_charging,
        );
    }
}

fn draw_tray_device_glyph(
    canvas: &Canvas,
    kind: DeviceKind,
    x: f32,
    y: f32,
    size: f32,
    argb: u32,
    cutout: u32,
) {
    match kind {
        DeviceKind::Mouse => {
            // At 16-20 px the outline mouse loses its detail; a bolder filled
            // silhouette stays legible in the notification area.
            let mw = size * 0.56;
            let mh = size * 0.84;
            let mx = x + (size - mw) * 0.5;
            let my = y + (size - mh) * 0.5;
            let outline = (size * 0.07).max(1.0);
            canvas.fill_rounded_rect(mx, my, mw, mh, mw * 0.48, argb);
            canvas.stroke_rounded_rect(BoxRect::new(mx, my, mw, mh), mw * 0.48, outline, argb);
            let cx = x + size * 0.5;
            canvas.draw_line(
                cx,
                my + mh * 0.06,
                cx,
                my + mh * 0.44,
                (size * 0.10).max(1.3),
                cutout,
            );
            let wheel_w = mw * 0.24;
            let wheel_h = mh * 0.15;
            canvas.fill_rounded_rect(
                cx - wheel_w * 0.5,
                my + mh * 0.19,
                wheel_w,
                wheel_h,
                wheel_w * 0.45,
                cutout,
            );
        }
        DeviceKind::Keyboard => {
            // Pre-built keyboard glyph: filled body + cut-out key caps and a
            // wide space bar; it stays recognizable at the same 16-20 px size
            // as the mouse icon.
            let kw = size * 0.90;
            let kh = size * 0.56;
            let kx = x + (size - kw) * 0.5;
            let ky = y + (size - kh) * 0.5;
            let radius = size * 0.14;
            let outline = (size * 0.05).max(1.0);
            canvas.fill_rounded_rect(kx, ky, kw, kh, radius, argb);
            canvas.stroke_rounded_rect(BoxRect::new(kx, ky, kw, kh), radius, outline, argb);
            let key_h = (size * 0.095).max(1.4);
            let key_w = key_h * 1.35;
            let row1_y = ky + kh * 0.24;
            let row2_y = ky + kh * 0.56;
            let span = kw * 0.74 - key_w;
            for idx in 0..4 {
                let dx = kx + kw * 0.13 + span * (idx as f32 / 3.0);
                canvas.fill_rounded_rect(dx, row1_y, key_w, key_h, key_h * 0.30, cutout);
            }
            canvas.fill_rounded_rect(
                kx + kw * 0.22,
                row2_y,
                kw * 0.56,
                key_h,
                key_h * 0.35,
                cutout,
            );
        }
        _ => canvas.draw_device_icon(kind, x, y, size, argb),
    }
}

fn build_tooltip(snapshots: &[DeviceSnapshot], lang: Lang) -> String {
    if snapshots.is_empty() {
        return lang.tooltip_empty().to_string();
    }
    let mut lines = Vec::with_capacity(snapshots.len() + 1);
    lines.push(lang.tooltip_header().to_string());
    for snap in snapshots.iter().take(4) {
        let value = lang.tooltip_device_value(snap);
        let short_name = shorten_name(&snap.name, 18);
        lines.push(format!(
            "{} {}: {}",
            lang.device_kind_label(snap.kind),
            short_name,
            value
        ));
    }
    lines.join("\n")
}

fn shorten_name(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars {
        name.to_string()
    } else {
        let head: String = name.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

unsafe fn append_item(
    menu: windows_sys::Win32::UI::WindowsAndMessaging::HMENU,
    id: u32,
    text: &str,
    checked: bool,
) {
    let wide = to_wide(text);
    let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
    AppendMenuW(menu, flags, id as usize, wide.as_ptr());
}

fn to_wide(text: &str) -> Vec<u16> {
    OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn write_wide_fixed(dest: &mut [u16], text: &str) {
    dest.fill(0);
    if dest.is_empty() {
        return;
    }
    let max_len = dest.len() - 1;
    for (idx, code) in OsStr::new(text).encode_wide().take(max_len).enumerate() {
        dest[idx] = code;
    }
}
