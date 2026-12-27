//! Tables: text boxes in a grid, with separators drawn cell by cell.
use super::{object, stroke::dashed, Expr, Fields, Kind, Pt, Reader, Shape, Transform};

impl Reader<'_> {
    pub(super) fn table(&mut self, f: Fields<'_, '_>, component: Option<usize>) -> Option<()> {
        // A merged cell keeps its place with (span 0 0).
        let cells: Vec<Expr<'_>> = f
            .get("cells")
            .entries()
            .filter(|c| c.key == "table_cell" && c.field("span").first() != "0")
            .collect();
        let mut corners: Vec<[Pt; 2]> = Vec::with_capacity(cells.len());
        let mut turned = false;
        for cell in &cells {
            if self.cancelled() {
                return None;
            }
            turned |= cell.field("angle").number().unwrap_or(0.) != 0.;
            if let (Some(a), Some(b)) = (cell.field("start").pair(), cell.field("end").pair()) {
                corners.push([
                    [a[0].min(b[0]), a[1].min(b[1])],
                    [a[0].max(b[0]), a[1].max(b[1])],
                ]);
            }
            let mut text = *cell;
            text.key = "gr_text_box"; // the same record without a border
            let fields: Vec<_> = text.entries().collect();
            if self
                .text(text, Fields(&fields), Transform::identity(), component)
                .is_none()
            {
                self.warn("Skipped malformed table cell");
            }
        }
        if turned || corners.len() != cells.len() {
            self.warn("Borders of rotated tables not displayed");
            return Some(());
        }
        let [lo, hi] = corners.iter().copied().reduce(|a, b| {
            [
                [a[0][0].min(b[0][0]), a[0][1].min(b[0][1])],
                [a[1][0].max(b[1][0]), a[1][1].max(b[1][1])],
            ]
        })?;
        let (border, inner) = (f.get("border"), f.get("separators"));
        let on = |e: Expr<'_>, key: &str| e.field(key).first() == "yes";
        let (external, header) = (on(border, "external"), on(border, "header"));
        let (rows, columns) = (on(inner, "rows"), on(inner, "cols"));
        let mut lines = [Vec::new(), Vec::new()]; // with the border's pen, the inner pen
        for &[[left, top], [right, bottom]] in &corners {
            let head = header && top == lo[1];
            let pen = usize::from(!head);
            if right < hi[0] && (head || columns) {
                lines[pen].push(([right, top], [right, bottom]));
            }
            if bottom < hi[1] && (head || rows) {
                lines[pen].push(([right, bottom], [left, bottom]));
            }
        }
        if external {
            let [[l, t], [r, b]] = [lo, hi];
            let path = [[l, t], [r, t], [r, b], [l, b], [l, t]];
            lines[0].extend(path.windows(2).map(|e| (e[0], e[1])));
        }
        let kind = component.map_or(Kind::Graphic, |_| Kind::Footprint);
        for (lines, pen) in lines.iter().zip([border, inner]) {
            let stroke = pen.field("stroke");
            let width = match stroke.field("width").nm() {
                Some(w) if w > 0 => w,
                _ => 100_000,
            };
            let mut item = object(kind, self.layers(f)?, 0, component);
            item.width = width;
            let sides = lines.iter().map(|&(a, b)| Shape::Stroke(a, b, width));
            item.shapes.extend(sides);
            let style = stroke.field("type").first();
            if let Some(pattern) = self.setup.dashes.pattern(style, width) {
                if !dashed(&mut item.shapes, &pattern, false, &mut self.budget) {
                    self.warn("Very dense dashed lines displayed as solid");
                }
            }
            if !item.shapes.is_empty() {
                self.board.objects.push(item);
            }
        }
        Some(())
    }
}
