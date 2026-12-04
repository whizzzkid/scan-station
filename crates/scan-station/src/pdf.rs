//! Lossless PDF page reorientation applied after a scan.
//!
//! Sheets fed into the ADF flipped over come out upside down and in reverse
//! order (last sheet's back first). Rather than re-encoding images, this sets
//! each page's `/Rotate` and rewrites the page tree order, so pixel data is
//! never touched.

use crate::error::{Result, ScanStationError};
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::path::Path;

/// Page attributes a page may inherit from an ancestor `/Pages` node
/// (PDF 32000-1:2008, 7.7.3.4). Flattening the tree must copy them down.
const INHERITABLE_KEYS: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

/// Valid values for `/Rotate` and for [`reorient`]'s `rotate_degrees`.
pub const VALID_ROTATIONS: [u16; 4] = [0, 90, 180, 270];

/// Rotate every page clockwise by `rotate_degrees` and optionally reverse page
/// order, rewriting `path` atomically. A no-op when there is nothing to change.
///
/// # Errors
///
/// Returns [`ScanStationError::Config`] for a rotation outside
/// [`VALID_ROTATIONS`], or [`ScanStationError::Scan`] if the PDF cannot be
/// parsed, has no pages, or cannot be written back.
pub fn reorient(path: &Path, rotate_degrees: u16, reverse_pages: bool) -> Result<()> {
    if !VALID_ROTATIONS.contains(&rotate_degrees) {
        return Err(ScanStationError::Config(format!(
            "invalid rotation {rotate_degrees}: expected one of {VALID_ROTATIONS:?}"
        )));
    }
    if rotate_degrees == 0 && !reverse_pages {
        return Ok(());
    }

    let mut doc = Document::load(path).map_err(|e| pdf_error(path, "parse", &e))?;
    let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
    if page_ids.is_empty() {
        return Err(ScanStationError::Scan(format!(
            "{} has no pages to reorient",
            path.display()
        )));
    }

    // Resolve inherited attributes before the tree is touched: once pages are
    // re-parented, their old ancestors no longer contribute.
    for &page_id in &page_ids {
        let inherited = inherited_attributes(&doc, page_id);
        let page = page_dict_mut(&mut doc, page_id)?;
        for (key, value) in inherited {
            if !page.has(&key) {
                page.set(key, value);
            }
        }
        let current = page
            .get(b"Rotate")
            .ok()
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(0);
        let rotated = (current + i64::from(rotate_degrees)).rem_euclid(360);
        page.set("Rotate", rotated);
    }

    if reverse_pages {
        let root_pages = root_pages_id(&doc)?;
        let kids: Vec<Object> = page_ids
            .iter()
            .rev()
            .map(|&id| Object::Reference(id))
            .collect();
        for &page_id in &page_ids {
            page_dict_mut(&mut doc, page_id)?.set("Parent", Object::Reference(root_pages));
        }
        let count = i64::try_from(kids.len()).unwrap_or(i64::MAX);
        let pages = doc
            .get_object_mut(root_pages)
            .and_then(Object::as_dict_mut)
            .map_err(|e| pdf_error(path, "read page tree of", &e))?;
        pages.set("Kids", kids);
        pages.set("Count", count);
        // Intermediate /Pages nodes are now unreferenced; drop them from output.
        doc.prune_objects();
    }

    let tmp = path.with_extension("reorient.tmp");
    doc.save(&tmp).map_err(|e| pdf_error(path, "write", &e))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        pdf_error(path, "replace", &e)
    })?;

    tracing::info!(
        output = %path.display(),
        pages = page_ids.len(),
        rotate_degrees,
        reverse_pages,
        "reoriented scan"
    );
    Ok(())
}

/// Walk `/Parent` links collecting the nearest ancestor value of each
/// inheritable key. Bounded by the page count to survive malformed cycles.
fn inherited_attributes(doc: &Document, page_id: ObjectId) -> Vec<(Vec<u8>, Object)> {
    let mut found: Vec<(Vec<u8>, Object)> = Vec::new();
    let mut parent = parent_of(doc, page_id);
    let mut hops = 0usize;
    while let Some(node_id) = parent {
        hops += 1;
        if hops > doc.objects.len() {
            break;
        }
        let Ok(node) = doc.get_dictionary(node_id) else {
            break;
        };
        for key in INHERITABLE_KEYS {
            if found.iter().all(|(k, _)| k.as_slice() != key)
                && let Ok(value) = node.get(key)
            {
                found.push((key.to_vec(), value.clone()));
            }
        }
        parent = parent_of(doc, node_id);
    }
    found
}

fn parent_of(doc: &Document, id: ObjectId) -> Option<ObjectId> {
    doc.get_dictionary(id)
        .ok()?
        .get(b"Parent")
        .ok()?
        .as_reference()
        .ok()
}

fn root_pages_id(doc: &Document) -> Result<ObjectId> {
    doc.catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|e| ScanStationError::Scan(format!("PDF catalog has no /Pages reference: {e}")))
}

fn page_dict_mut(doc: &mut Document, id: ObjectId) -> Result<&mut Dictionary> {
    doc.get_object_mut(id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| ScanStationError::Scan(format!("PDF page {id:?} is not a dictionary: {e}")))
}

fn pdf_error(path: &Path, action: &str, err: &dyn std::fmt::Display) -> ScanStationError {
    ScanStationError::Scan(format!("failed to {action} {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    /// Build a PDF whose pages carry a `/Label` so order can be asserted.
    /// With `nested`, pages sit under an intermediate `/Pages` node that holds
    /// the inherited `/MediaBox` and `/Rotate`.
    fn write_pdf(path: &Path, labels: &[&str], nested: bool) {
        let mut doc = Document::with_version("1.5");
        let root_pages = doc.new_object_id();
        let parent = if nested {
            doc.new_object_id()
        } else {
            root_pages
        };
        let page_ids: Vec<ObjectId> = labels
            .iter()
            .map(|label| {
                let mut page = dictionary! {
                    "Type" => "Page",
                    "Parent" => parent,
                    "Label" => Object::string_literal(*label),
                };
                if !nested {
                    page.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
                }
                doc.add_object(page)
            })
            .collect();
        let kids: Vec<Object> = page_ids.iter().map(|&id| id.into()).collect();
        let count = i64::try_from(labels.len()).unwrap();
        if nested {
            doc.objects.insert(
                parent,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Parent" => root_pages,
                    "Kids" => kids,
                    "Count" => count,
                    "MediaBox" => vec![0.into(), 0.into(), 100.into(), 200.into()],
                    "Rotate" => 90,
                }),
            );
            doc.objects.insert(
                root_pages,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![parent.into()],
                    "Count" => count,
                }),
            );
        } else {
            doc.objects.insert(
                root_pages,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => kids,
                    "Count" => count,
                }),
            );
        }
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }

    fn pages(path: &Path) -> Vec<(String, i64, Vec<i64>)> {
        let doc = Document::load(path).unwrap();
        doc.get_pages()
            .into_values()
            .map(|id| {
                let page = doc.get_dictionary(id).unwrap();
                let label =
                    String::from_utf8(page.get(b"Label").unwrap().as_str().unwrap().to_vec())
                        .unwrap();
                let rotate = page.get(b"Rotate").map_or(0, |o| o.as_i64().unwrap());
                let media = page.get(b"MediaBox").map_or_else(
                    |_| Vec::new(),
                    |o| {
                        o.as_array()
                            .unwrap()
                            .iter()
                            .map(|n| n.as_i64().unwrap())
                            .collect()
                    },
                );
                (label, rotate, media)
            })
            .collect()
    }

    fn labels(path: &Path) -> Vec<String> {
        pages(path).into_iter().map(|(l, _, _)| l).collect()
    }

    #[test]
    fn rotates_and_reverses_flat_tree() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        write_pdf(&pdf, &["s1-front", "s1-back", "s2-front"], false);

        reorient(&pdf, 180, true).unwrap();

        let got = pages(&pdf);
        assert_eq!(labels(&pdf), ["s2-front", "s1-back", "s1-front"]);
        assert!(got.iter().all(|(_, r, _)| *r == 180), "got: {got:?}");
    }

    #[test]
    fn rotate_only_keeps_order() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        write_pdf(&pdf, &["a", "b"], false);

        reorient(&pdf, 90, false).unwrap();

        assert_eq!(labels(&pdf), ["a", "b"]);
        assert!(pages(&pdf).iter().all(|(_, r, _)| *r == 90));
    }

    #[test]
    fn reverse_only_keeps_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        write_pdf(&pdf, &["a", "b"], false);

        reorient(&pdf, 0, true).unwrap();

        assert_eq!(labels(&pdf), ["b", "a"]);
        assert!(pages(&pdf).iter().all(|(_, r, _)| *r == 0));
    }

    #[test]
    fn nested_tree_keeps_inherited_attributes_when_flattened() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        write_pdf(&pdf, &["a", "b"], true);

        reorient(&pdf, 180, true).unwrap();

        let got = pages(&pdf);
        assert_eq!(labels(&pdf), ["b", "a"]);
        // Inherited /Rotate 90 + 180, inherited /MediaBox copied onto each page.
        for (_, rotate, media) in &got {
            assert_eq!(*rotate, 270, "got: {got:?}");
            assert_eq!(media, &[0, 0, 100, 200], "got: {got:?}");
        }
    }

    #[test]
    fn rotation_wraps_past_360() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        write_pdf(&pdf, &["a"], true);

        reorient(&pdf, 270, false).unwrap();

        assert_eq!(pages(&pdf)[0].1, 0);
    }

    #[test]
    fn noop_leaves_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        std::fs::write(&pdf, b"not a pdf").unwrap();

        reorient(&pdf, 0, false).unwrap();

        assert_eq!(std::fs::read(&pdf).unwrap(), b"not a pdf");
    }

    #[test]
    fn rejects_invalid_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        write_pdf(&pdf, &["a"], false);

        let err = reorient(&pdf, 45, false).unwrap_err();
        assert!(
            err.to_string().contains("invalid rotation 45"),
            "got: {err}"
        );
    }

    #[test]
    fn corrupt_pdf_errors_and_preserves_original() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        std::fs::write(&pdf, b"not a pdf").unwrap();

        let err = reorient(&pdf, 180, true).unwrap_err();
        assert!(err.to_string().contains("failed to parse"), "got: {err}");
        assert_eq!(std::fs::read(&pdf).unwrap(), b"not a pdf");
        assert!(!pdf.with_extension("reorient.tmp").exists());
    }
}
