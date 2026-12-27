use super::*;
use egui::{
    text::{CCursor, CCursorRange},
    Button, PopupCloseBehavior, ScrollArea, TextEdit,
};

#[derive(Default)]
pub(super) struct Search {
    query: String,
    hits: Vec<Hit>,
    current: usize,
    limit: usize,
}

impl Search {
    pub(super) fn show(&mut self, ui: &mut Ui, scene: &Scene) -> Option<Hit> {
        let id = ui.id().with("pcb.find");
        let edit = id.with("query");
        let shortcut = ui.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND, Key::F) || i.consume_key(Modifiers::CTRL, Key::F)
        });
        if shortcut {
            Popup::open_id(ui.ctx(), id);
        }
        let r = ui
            .selectable_label(Popup::is_id_open(ui.ctx(), id), "Find")
            .on_hover_text("Find by reference, value or net · Ctrl+F");
        let focus = shortcut || r.clicked();
        let mut picked = None;
        Popup::from_toggle_button_response(&r)
            .id(id)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                compact(ui);
                let screen = ui.ctx().screen_rect();
                ui.set_width((screen.width() - 36.).clamp(100., 310.));
                ui.set_max_height(screen.height() * 0.7);
                if focus {
                    let mut state = TextEdit::load_state(ui.ctx(), edit).unwrap_or_default();
                    let end = CCursor::new(self.query.chars().count());
                    state
                        .cursor
                        .set_char_range(Some(CCursorRange::two(CCursor::new(0), end)));
                    state.store(ui.ctx(), edit);
                }
                let (up, down, enter) = ui.input_mut(|i| {
                    (
                        i.consume_key(Modifiers::NONE, Key::ArrowUp),
                        i.consume_key(Modifiers::NONE, Key::ArrowDown),
                        i.consume_key(Modifiers::NONE, Key::Enter),
                    )
                });
                let text = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .id(edit)
                        .desired_width(f32::INFINITY)
                        .hint_text("Reference, value or net"),
                );
                // The popup's first sizing pass disables its widgets. Request
                // focus *after* registration so it survives that pass.
                if focus {
                    text.request_focus();
                }
                let changed = text.changed();
                if changed {
                    self.current = 0;
                    self.lookup(scene, 64);
                }
                if self.hits.is_empty() {
                    ui.weak(if self.query.trim().is_empty() {
                        "Type to search parts and nets"
                    } else {
                        "No matching parts or nets"
                    });
                    return;
                }
                if up {
                    self.current = self.current.saturating_sub(1);
                }
                if down {
                    self.current = (self.current + 1).min(self.hits.len() - 1);
                }
                if enter {
                    picked = Some(self.hits[self.current]);
                }

                // Ask the index for more only on demand. Common values may
                // match thousands of parts, but layout stays viewport-sized.
                let row = 22.;
                let height = (screen.height() * 0.45).min(250.);
                let mut scroll = ScrollArea::vertical().max_height(height);
                if changed || up || down || focus {
                    let y = self.current as f32 * (row + ui.spacing().item_spacing.y);
                    scroll = scroll.vertical_scroll_offset((y - height * 0.5).max(0.));
                }
                scroll.show_rows(ui, row, self.hits.len().min(self.limit), |ui, range| {
                    for i in range {
                        let label = match self.hits[i] {
                            Hit::Component(n) => {
                                let c = &scene.board.components[n];
                                format!(
                                    "{}   ·   {}   ·   {}",
                                    c.reference, c.value, scene.board.layers[c.layer]
                                )
                            }
                            Hit::Net(n) => format!("Net   ·   {}", scene.board.nets[n]),
                        };
                        let button = Button::selectable(i == self.current, &label)
                            .right_text("")
                            .truncate();
                        if ui
                            .add_sized([ui.available_width(), row], button)
                            .on_hover_text(label)
                            .clicked()
                        {
                            picked = Some(self.hits[i]);
                        }
                    }
                });
                if self.hits.len() > self.limit
                    && (self.current == self.limit || ui.button("More results…").clicked())
                {
                    self.lookup(scene, self.limit * 2);
                    ui.memory_mut(|m| m.request_focus(edit));
                }
                ui.weak("Up / Down to navigate · Enter to show · Esc to close");
                if picked.is_some() {
                    ui.memory_mut(|m| m.surrender_focus(edit));
                    ui.close();
                }
            });
        picked
    }

    fn lookup(&mut self, scene: &Scene, limit: usize) {
        self.limit = limit;
        self.hits = scene.index.search(&scene.board, &self.query, limit + 1);
    }
}
