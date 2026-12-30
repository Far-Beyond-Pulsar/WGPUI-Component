//! What an editor with a timeline is drawn from.
//!
//! | Module | What |
//! |--------|------|
//! | `surface` | a GPU canvas: shapes, text and areas that react, painted by functions over the editor |
//! | `lanes` | a time surface on it: ruler, rows, zoom, pan, snapping, box selection, playhead |
//! | `clock` | the preview's clock |
//!
//! An editor owns a [`Lanes`] and a [`Clock`], paints its rows in a
//! [`CanvasSpec`] and turns what the canvas reports into [`LaneEv`]s. Times are
//! in seconds. Text is the editor's: this module has none to translate.

mod clock;
mod lanes;
mod surface;

pub use clock::{snap, Clock, RATES};
pub use lanes::{bar, flag, LaneEv, Lanes, Row, RULER};
pub use surface::{
    alpha, hex, mix, segment_distance, to_hsla, Align, Area, Canvas2d, CanvasSpec, Ev, Hit, HitKey,
    Label, Look, Painter, Pointer, Pt, Rgba4, Shape, ShapeRenderer, ORANGE,
};
