mod carousel;
mod scroll_mask;
mod state;

pub use carousel::{
    Carousel, CarouselContent, CarouselItem, CarouselNext, CarouselPagination,
    CarouselPaginationItem, CarouselPrevious,
};
pub use state::{CarouselEvent, CarouselState};

use gpui::{App, KeyBinding};

use crate::actions::{SelectDown, SelectFirst, SelectLast, SelectLeft, SelectRight, SelectUp};

pub(super) const CONTEXT: &str = "Carousel";

struct CarouselInit;
#[cfg(not(target_family = "wasm"))]
impl crate::registry::UiComponentInit for CarouselInit {
    fn init(&self, cx: &mut App) {
        init(cx);
    }
}
#[cfg(not(target_family = "wasm"))]
crate::register_ui_component!(CarouselInit);

pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("left", SelectLeft, Some(CONTEXT)),
        KeyBinding::new("right", SelectRight, Some(CONTEXT)),
        KeyBinding::new("up", SelectUp, Some(CONTEXT)),
        KeyBinding::new("down", SelectDown, Some(CONTEXT)),
        KeyBinding::new("home", SelectFirst, Some(CONTEXT)),
        KeyBinding::new("end", SelectLast, Some(CONTEXT)),
    ]);
}
