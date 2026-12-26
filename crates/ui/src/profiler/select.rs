//! Clicking a bar selects its element in the Inspector.
//!
//! A recorded span keeps only a hash of its element's `GlobalElementId` and
//! the source location it was built at. The Inspector selects by a live
//! `InspectorElementId`, so the element is looked up among the ones the
//! Inspector listed for the frame on screen.

use gpui::{Inspector, Window};

/// What a recorded span knows about its element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpanElement {
    pub(crate) id_hash: u64,
    pub(crate) file: &'static str,
    pub(crate) line: u32,
}

impl SpanElement {
    /// `None` for an element without an id (hash zero) or without a source
    /// location: the Inspector's element tree holds neither.
    pub(crate) fn from_attribution(attribution: &gpui::ElementAttribution) -> Option<Self> {
        let (file, line) = attribution.source_location?;
        (attribution.global_id_hash != 0).then_some(Self {
            id_hash: attribution.global_id_hash,
            file,
            line,
        })
    }
}

/// The first candidate built at `wanted`'s source location with its id. The
/// id is hashed only for candidates whose location matches.
fn find_element<'a, T>(
    wanted: SpanElement,
    candidates: &'a [T],
    location: impl Fn(&T) -> (&str, u32),
    id_hash: impl Fn(&T) -> u64,
) -> Option<&'a T> {
    candidates.iter().find(|candidate| {
        location(candidate) == (wanted.file, wanted.line) && id_hash(candidate) == wanted.id_hash
    })
}

/// Makes `element` the Inspector's selection. Returns `false`, leaving the
/// selection as it was, when the element is not on screen any more.
pub(crate) fn select_in_inspector(
    inspector: &mut Inspector,
    element: SpanElement,
    window: &mut Window,
) -> bool {
    let found = find_element(
        element,
        inspector.element_infos(),
        |info| (&info.source_file[..], info.source_line),
        |info| gpui::element_id_hash(&info.global_id),
    )
    .map(|info| info.inspector_id.clone());
    let Some(id) = found else {
        return false;
    };
    inspector.set_active_element_id(id, window);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attribution(
        global_id_hash: u64,
        source_location: Option<(&'static str, u32)>,
    ) -> gpui::ElementAttribution {
        gpui::ElementAttribution {
            type_name: "Div",
            global_id_hash,
            source_location,
        }
    }

    #[test]
    fn a_span_without_an_id_or_a_location_selects_nothing() {
        assert!(SpanElement::from_attribution(&attribution(0, Some(("a.rs", 1)))).is_none());
        assert!(SpanElement::from_attribution(&attribution(7, None)).is_none());
        assert_eq!(
            SpanElement::from_attribution(&attribution(7, Some(("a.rs", 1)))),
            Some(SpanElement {
                id_hash: 7,
                file: "a.rs",
                line: 1
            })
        );
    }

    #[test]
    fn an_element_is_found_by_both_its_location_and_its_id() {
        let wanted = SpanElement {
            id_hash: 7,
            file: "a.rs",
            line: 2,
        };
        let candidates: [(&'static str, u32, u64); 4] = [
            ("a.rs", 1, 7),
            ("b.rs", 2, 7),
            ("a.rs", 2, 8),
            ("a.rs", 2, 7),
        ];
        let found = find_element(wanted, &candidates, |c| (c.0, c.1), |c| c.2);
        assert_eq!(found, Some(&candidates[3]));
        assert_eq!(
            find_element(wanted, &candidates[..3], |c| (c.0, c.1), |c| c.2),
            None
        );
    }
}
