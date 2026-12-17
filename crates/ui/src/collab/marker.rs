use gpui::{div, px, rgb, App, Entity, IntoElement, ParentElement as _, RenderOnce, Styled as _, Window};
use ::collab::FieldKey;

use super::CollabHub;

/// Small colored dots beside a field for each other participant who has it
/// focused. Place next to a bound input.
#[derive(IntoElement)]
pub struct RemoteFieldMarker {
    hub: Entity<CollabHub>,
    key: FieldKey,
}

impl RemoteFieldMarker {
    pub fn new(hub: &Entity<CollabHub>, key: FieldKey) -> Self {
        Self { hub: hub.clone(), key }
    }
}

impl RenderOnce for RemoteFieldMarker {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let peers = self.hub.read(cx).peers_on(self.key);
        let mut row = div().flex().flex_row().gap(px(3.));
        for (_, color) in peers {
            row = row.child(div().size(px(8.)).rounded_full().bg(rgb(color)));
        }
        row
    }
}
