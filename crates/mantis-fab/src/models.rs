//! Download and cache 3D part models and datasheets.

use anyhow::{Context, Result, bail};
use mantis_core::Board;
use mantis_core::model3d::Mesh;
pub use mantis_core::model3d::ModelStore;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub fn cache_dir(kind: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    home.join("Library/Caches/Mantis").join(kind)
}

fn safe(id: &str) -> Result<&str> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("bad cache key `{id}`");
    }
    Ok(id)
}

fn get(url: &str) -> Result<Vec<u8>> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(40)).user_agent("Mozilla/5.0 (Macintosh) Mantis/0.1").build();
    let mut bytes = Vec::new();
    use std::io::Read;
    agent.get(url).call().with_context(|| format!("fetching {url}"))?.into_reader().take(40_000_000).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The model's text, from the cache when present. `network` allows a download.
pub fn model_text(id: &str, network: bool) -> Result<String> {
    let path = cache_dir("models").join(format!("{}.obj", safe(id)?));
    if let Ok(text) = std::fs::read_to_string(&path) {
        return Ok(text);
    }
    if !network {
        bail!("model {id} is not cached");
    }
    let bytes = get(&format!("https://modules.easyeda.com/3dmodel/{id}"))?;
    let text = String::from_utf8(bytes).context("model is not text")?;
    if !text.contains("\nv ") && !text.starts_with("v ") {
        bail!("EasyEDA has no 3D model {id}");
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, &text)?;
    Ok(text)
}

pub fn load_mesh(id: &str, network: bool) -> Result<Mesh> {
    Mesh::from_obj(&model_text(id, network)?)
}

/// Make sure every model the board uses is in `store`. Returns how many were added.
pub fn load_for_board(board: &Board, store: &mut ModelStore, network: bool) -> usize {
    let mut added = 0;
    for id in board.parts.values().filter_map(|p| p.model.as_ref()).map(|m| m.id.clone()) {
        if store.contains_key(&id) {
            continue;
        }
        if let Ok(mesh) = load_mesh(&id, network) {
            store.insert(id, Arc::new(mesh));
            added += 1;
        }
    }
    added
}

/// Model ids the board needs that are not loaded yet.
pub fn missing(board: &Board, store: &ModelStore) -> Vec<String> {
    let mut ids: Vec<String> = board.parts.values().filter_map(|p| p.model.as_ref()).map(|m| m.id.clone()).filter(|id| !store.contains_key(id)).collect();
    ids.sort();
    ids.dedup();
    ids
}

/// A datasheet's PDF, from the cache when present. PDFs are cached by `key`.
pub fn datasheet_pdf(key: &str, url: &str) -> Result<Vec<u8>> {
    let path = cache_dir("datasheets").join(format!("{}.pdf", safe(key)?));
    if let Ok(b) = std::fs::read(&path) {
        return Ok(b);
    }
    let b = get(url)?;
    if !b.starts_with(b"%PDF") {
        bail!("the datasheet link did not return a PDF");
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, &b)?;
    Ok(b)
}

/// A datasheet's text, page by page. PDFs are cached by `key`.
pub fn datasheet_pages(key: &str, url: &str) -> Result<Vec<String>> {
    let pages = pdf_text(&datasheet_pdf(key, url)?)?;
    if pages.iter().all(|p| p.trim().is_empty()) {
        bail!("the datasheet has no extractable text (it may be scanned images)");
    }
    Ok(pages)
}

/// A PDF's text, page by page. A page with no text layer (a scan, a drawing) comes back empty.
pub fn pdf_text(bytes: &[u8]) -> Result<Vec<String>> {
    // The extractor can panic on malformed files; a bad PDF must not take the app down.
    std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem_by_pages(bytes)).map_err(|_| anyhow::anyhow!("the PDF could not be read"))?.context("extracting the PDF's text")
}

/// How many pages a PDF has, without reading their text.
pub fn pdf_page_count(bytes: &[u8]) -> Result<usize> {
    let doc = std::panic::catch_unwind(|| lopdf::Document::load_mem(bytes)).map_err(|_| anyhow::anyhow!("the PDF could not be read"))?.context("reading the PDF")?;
    Ok(doc.get_pages().len())
}

/// A new PDF holding only `pages` (numbered from 1) of `bytes`, so a few pages of a long
/// document can be shown to the model as pages, drawings and all.
pub fn pdf_extract_pages(bytes: &[u8], pages: &[usize]) -> Result<Vec<u8>> {
    let run = || -> Result<Vec<u8>> {
        let mut doc = lopdf::Document::load_mem(bytes).context("reading the PDF")?;
        let total = doc.get_pages().len();
        for &p in pages {
            if p == 0 || p > total {
                bail!("page {p} does not exist; the document has {total} pages");
            }
        }
        let drop: Vec<u32> = (1..=total as u32).filter(|n| !pages.contains(&(*n as usize))).collect();
        doc.delete_pages(&drop);
        doc.prune_objects();
        doc.compress();
        let mut out = Vec::new();
        doc.save_to(&mut out).context("writing the pages")?;
        Ok(out)
    };
    std::panic::catch_unwind(run).map_err(|_| anyhow::anyhow!("the PDF could not be split"))?
}

/// The pages that best match `find`, most relevant first, as (page number, text).
pub fn search_pages(pages: &[String], find: &str, max_pages: usize, max_chars: usize) -> Vec<(usize, String)> {
    let terms: Vec<String> = find.to_lowercase().split_whitespace().filter(|t| t.len() > 1).map(String::from).collect();
    let mut scored: Vec<(usize, usize)> = pages
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let lower = p.to_lowercase();
            (terms.iter().map(|t| lower.matches(t.as_str()).count().min(8)).sum::<usize>() + terms.iter().filter(|t| lower.contains(t.as_str())).count() * 4, i)
        })
        .collect();
    if terms.is_empty() {
        scored = (0..pages.len()).map(|i| (pages.len() - i, i)).collect();
    }
    scored.retain(|s| s.0 > 0);
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(max_pages)
        .map(|(_, i)| {
            let text: String = pages[i].split_whitespace().collect::<Vec<_>>().join(" ");
            (i + 1, text.chars().take(max_chars).collect())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_pin_page_first() {
        let pages = vec!["General description of the regulator".to_string(), "Pin Configuration\n1 VIN input\n2 GND ground\n3 EN enable".to_string(), "Package outline".to_string()];
        let hits = search_pages(&pages, "pin configuration EN", 2, 500);
        assert_eq!(hits[0].0, 2);
        assert!(hits[0].1.contains("3 EN enable"));
    }

    #[test]
    fn rejects_path_tricks_in_cache_keys() {
        assert!(model_text("../../etc/passwd", false).is_err());
    }
}
