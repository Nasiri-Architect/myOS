// user/compositor/src/grid.rs
//! Configurable desktop grid math (default 16x9). Clients never see grid dimensions.

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Copy, Clone, Debug)]
pub struct GridLayout {
    pub screen_w: u32,
    pub screen_h: u32,
    pub cols: u16,
    pub rows: u16,
    pub cell_w: u32,
    pub cell_h: u32,
    pub margin_x: u32,
    pub margin_y: u32,
}

impl GridLayout {
    pub fn new(screen_w: u32, screen_h: u32, cols: u16, rows: u16) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let cell_w = screen_w / u32::from(cols);
        let cell_h = screen_h / u32::from(rows);
        let margin_x = (screen_w.saturating_sub(cell_w * u32::from(cols))) / 2;
        let margin_y = (screen_h.saturating_sub(cell_h * u32::from(rows))) / 2;
        Self {
            screen_w,
            screen_h,
            cols,
            rows,
            cell_w,
            cell_h,
            margin_x,
            margin_y,
        }
    }

    pub fn client_rect(&self, col: u16, row: u16, span_w: u16, span_h: u16, fullscreen: bool) -> PixelRect {
        if fullscreen {
            return PixelRect {
                x: 0,
                y: 0,
                w: self.screen_w,
                h: self.screen_h,
            };
        }
        let c = col.min(self.cols - 1);
        let r = row.min(self.rows - 1);
        let sw = span_w.max(1).min(self.cols - c);
        let sh = span_h.max(1).min(self.rows - r);
        PixelRect {
            x: self.margin_x + u32::from(c) * self.cell_w,
            y: self.margin_y + u32::from(r) * self.cell_h,
            w: u32::from(sw) * self.cell_w,
            h: u32::from(sh) * self.cell_h,
        }
    }
}

pub fn union_rect(a: Option<PixelRect>, b: PixelRect) -> PixelRect {
    let Some(a) = a else {
        return b;
    };
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.w).max(b.x + b.w);
    let y1 = (a.y + a.h).max(b.y + b.h);
    PixelRect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}
