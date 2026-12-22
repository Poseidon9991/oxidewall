use eframe::egui::{pos2, vec2, Color32, Painter, Rect, Stroke, Vec2};

pub fn paint_play(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.36;
    let pts = vec![
        pos2(c.x - r * 0.65, c.y - r * 0.9),
        pos2(c.x - r * 0.65, c.y + r * 0.9),
        pos2(c.x + r * 0.95, c.y),
    ];
    p.add(eframe::egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

pub fn paint_pause(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let bar_w = s * 0.2;
    let bar_h = s * 0.62;
    let gap = s * 0.14;
    let left = Rect::from_center_size(pos2(c.x - gap - bar_w * 0.5, c.y), vec2(bar_w, bar_h));
    let right = Rect::from_center_size(pos2(c.x + gap + bar_w * 0.5, c.y), vec2(bar_w, bar_h));
    p.rect_filled(left, 1.0, color);
    p.rect_filled(right, 1.0, color);
}

pub fn paint_volume(p: &Painter, rect: Rect, muted: bool, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let stroke = Stroke::new(1.4_f32, color);

    // Speaker body + cone
    let box_rect = Rect::from_center_size(pos2(c.x - s * 0.22, c.y), vec2(s * 0.2, s * 0.28));
    p.rect_filled(box_rect, 1.0, color);
    let cone = vec![
        pos2(c.x - s * 0.15, c.y - s * 0.14),
        pos2(c.x + s * 0.08, c.y - s * 0.34),
        pos2(c.x + s * 0.08, c.y + s * 0.34),
        pos2(c.x - s * 0.15, c.y + s * 0.14),
    ];
    p.add(eframe::egui::Shape::convex_polygon(cone, color, Stroke::NONE));

    if muted {
        let x1 = pos2(c.x + s * 0.18, c.y - s * 0.16);
        let x2 = pos2(c.x + s * 0.42, c.y + s * 0.16);
        let x3 = pos2(c.x + s * 0.42, c.y - s * 0.16);
        let x4 = pos2(c.x + s * 0.18, c.y + s * 0.16);
        p.line_segment([x1, x2], stroke);
        p.line_segment([x3, x4], stroke);
    } else {
        p.line_segment([pos2(c.x + s * 0.22, c.y - s * 0.16), pos2(c.x + s * 0.26, c.y)], stroke);
        p.line_segment([pos2(c.x + s * 0.26, c.y), pos2(c.x + s * 0.22, c.y + s * 0.16)], stroke);
        p.line_segment([pos2(c.x + s * 0.34, c.y - s * 0.26), pos2(c.x + s * 0.42, c.y)], stroke);
        p.line_segment([pos2(c.x + s * 0.42, c.y), pos2(c.x + s * 0.34, c.y + s * 0.26)], stroke);
    }
}

pub fn paint_refresh(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.34;
    let stroke = Stroke::new(1.5_f32, color);
    let start = 0.28_f32;
    let sweep = std::f32::consts::TAU * 0.78;
    let end = start + sweep;
    let steps = 20;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let a = start + sweep * (i as f32 / steps as f32);
        pts.push(pos2(c.x + r * a.cos(), c.y + r * a.sin()));
    }
    p.add(eframe::egui::Shape::line(pts, stroke));

    let arc_end = pos2(c.x + r * end.cos(), c.y + r * end.sin());
    let dir = vec2(-end.sin(), end.cos());
    let normal = vec2(end.cos(), end.sin());
    let tip = arc_end + dir * (r * 0.42);
    let base_l = arc_end - dir * (r * 0.20) + normal * (r * 0.44);
    let base_r = arc_end - dir * (r * 0.20) - normal * (r * 0.44);
    p.add(eframe::egui::Shape::convex_polygon(
        vec![tip, base_l, base_r],
        color,
        Stroke::NONE,
    ));
}

pub fn paint_history(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.36;
    let stroke = Stroke::new(1.4_f32, color);
    p.circle_stroke(c, r, stroke);
    p.line_segment([c, pos2(c.x, c.y - r * 0.52)], stroke);
    p.line_segment([c, pos2(c.x + r * 0.38, c.y + r * 0.22)], stroke);
}

pub fn paint_web_globe(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.36;
    let stroke = Stroke::new(1.3_f32, color);
    p.circle_stroke(c, r, stroke);
    p.line_segment([pos2(c.x - r, c.y), pos2(c.x + r, c.y)], stroke);
    p.line_segment([pos2(c.x, c.y - r), pos2(c.x, c.y + r)], stroke);
    p.add(eframe::egui::Shape::ellipse_stroke(c, vec2(r * 0.52, r), stroke));
}

pub fn paint_folder(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let stroke = Stroke::new(1.3_f32, color);
    let pts = vec![
        pos2(c.x - s * 0.38, c.y - s * 0.24),
        pos2(c.x - s * 0.08, c.y - s * 0.24),
        pos2(c.x, c.y - s * 0.14),
        pos2(c.x + s * 0.38, c.y - s * 0.14),
        pos2(c.x + s * 0.38, c.y + s * 0.28),
        pos2(c.x - s * 0.38, c.y + s * 0.28),
    ];
    p.add(eframe::egui::Shape::closed_line(pts, stroke));
}

pub fn paint_close(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.24;
    let stroke = Stroke::new(1.4_f32, color);
    p.line_segment([pos2(c.x - r, c.y - r), pos2(c.x + r, c.y + r)], stroke);
    p.line_segment([pos2(c.x + r, c.y - r), pos2(c.x - r, c.y + r)], stroke);
}

pub fn paint_grid(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) * 0.34;
    let gap = s * 0.22;
    let cell = (s * 2.0 - gap) * 0.5;
    let stroke = Stroke::new(1.3_f32, color);
    for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let x0 = if dx < 0.0 { c.x - s } else { c.x + gap * 0.5 };
        let y0 = if dy < 0.0 { c.y - s } else { c.y + gap * 0.5 };
        let r = Rect::from_min_size(pos2(x0, y0), vec2(cell, cell));
        p.rect_stroke(r, 1.5, stroke);
    }
}

pub fn paint_widgets(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) * 0.36;
    let stroke = Stroke::new(1.3_f32, color);
    let left = Rect::from_min_max(pos2(c.x - s, c.y - s), pos2(c.x - s * 0.12, c.y + s));
    let top_r = Rect::from_min_max(pos2(c.x + s * 0.14, c.y - s), pos2(c.x + s, c.y - s * 0.12));
    let bot_r = Rect::from_min_max(pos2(c.x + s * 0.14, c.y + s * 0.14), pos2(c.x + s, c.y + s));
    p.rect_stroke(left, 1.5, stroke);
    p.rect_stroke(top_r, 1.5, stroke);
    p.rect_stroke(bot_r, 1.5, stroke);
}

pub fn paint_schedule(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) * 0.35;
    let stroke = Stroke::new(1.3_f32, color);
    let box_r = Rect::from_min_max(pos2(c.x - s, c.y - s * 0.72), pos2(c.x + s, c.y + s));
    p.rect_stroke(box_r, 1.5, stroke);
    p.line_segment([pos2(c.x - s, c.y - s * 0.18), pos2(c.x + s, c.y - s * 0.18)], stroke);
    p.line_segment([pos2(c.x - s * 0.45, c.y - s), pos2(c.x - s * 0.45, c.y - s * 0.45)], stroke);
    p.line_segment([pos2(c.x + s * 0.45, c.y - s), pos2(c.x + s * 0.45, c.y - s * 0.45)], stroke);
}

pub fn paint_settings(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let r_out = s * 0.42;
    let r_body = s * 0.31;
    let r_hole = s * 0.14;
    let stroke = Stroke::new(1.3_f32, color);

    const TEETH: usize = 8;
    let step = std::f32::consts::TAU / TEETH as f32;
    let half_tip = step * 0.16;
    let half_root = step * 0.25;
    let mut pts = Vec::with_capacity(TEETH * 4);
    for i in 0..TEETH {
        let a = i as f32 * step - std::f32::consts::FRAC_PI_2;
        for (ang, r) in [
            (a - half_root, r_body),
            (a - half_tip, r_out),
            (a + half_tip, r_out),
            (a + half_root, r_body),
        ] {
            pts.push(pos2(c.x + r * ang.cos(), c.y + r * ang.sin()));
        }
    }
    p.add(eframe::egui::Shape::closed_line(pts, stroke));
    p.circle_stroke(c, r_hole, stroke);
}

pub fn paint_taskbar(p: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) * 0.42;
    let stroke = Stroke::new(1.3_f32, color);
    let screen = Rect::from_center_size(c, vec2(s * 2.0, s * 1.56));
    p.rect_stroke(screen, 2.0, stroke);
    let bar = Rect::from_min_max(
        pos2(screen.left() + 2.2, screen.bottom() - 4.8),
        pos2(screen.right() - 2.2, screen.bottom() - 2.0),
    );
    p.rect_filled(bar, 1.0, color);
}

pub fn icon_size() -> Vec2 {
    vec2(16.0, 16.0)
}
