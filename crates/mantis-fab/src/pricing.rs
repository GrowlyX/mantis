//! Live part pricing and stock.
//!
//! PCBWay publishes no parts catalogue or component-pricing API, so prices
//! come from distributors. This reads LCSC's public product endpoint, which
//! returns the full price ladder and stock without a key. It is unofficial:
//! treat failures as "price unknown", never as zero.

use anyhow::{Context, Result};
use mantis_core::board::Board;
use mantis_core::parts::Offer;
use serde::Serialize;
use std::time::Duration;

const AGENT: &str = "Mantis/0.1";

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout(Duration::from_secs(15)).user_agent(AGENT).build()
}

/// Today's date as YYYY-MM-DD (UTC), without pulling in a date crate.
pub fn today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

/// What LCSC says about one product.
#[derive(Clone, Debug)]
pub struct LcscProduct {
    pub offer: Offer,
    pub mpn: String,
    pub manufacturer: String,
    pub description: String,
    pub package: String,
    pub datasheet: Option<String>,
    /// The parameter table on the product page.
    pub specs: std::collections::BTreeMap<String, String>,
}

/// Read one LCSC product by its `C` number.
pub fn lcsc_product(sku: &str) -> Result<LcscProduct> {
    let url = format!("https://wmsc.lcsc.com/ftps/wm/product/detail?productCode={sku}");
    let v: serde_json::Value = agent().get(&url).call().with_context(|| format!("LCSC lookup for {sku}"))?.into_json()?;
    let r = v.get("result").filter(|r| r.is_object()).with_context(|| format!("LCSC has no product {sku}"))?;
    let mut breaks: Vec<(u32, f64)> = r["productPriceList"]
        .as_array()
        .map(|a| a.iter().filter_map(|p| Some((p["ladder"].as_u64()? as u32, p["usdPrice"].as_f64()?))).collect())
        .unwrap_or_default();
    breaks.sort_by_key(|b| b.0);
    let text = |k: &str| r[k].as_str().unwrap_or_default().to_string();
    Ok(LcscProduct {
        offer: Offer {
            distributor: "LCSC".into(),
            sku: sku.to_string(),
            stock: r["stockNumber"].as_i64().unwrap_or(0),
            breaks,
            fetched: today(),
            url: format!("https://www.lcsc.com/product-detail/{sku}.html"),
        },
        mpn: text("productModel"),
        manufacturer: text("brandNameEn"),
        description: text("productIntroEn"),
        package: text("encapStandard"),
        datasheet: r["pdfUrl"].as_str().filter(|u| u.starts_with("http")).map(String::from),
        specs: r["paramVOList"]
            .as_array()
            .map(|a| a.iter().filter_map(|p| Some((p["paramNameEn"].as_str()?.to_string(), p["paramValueEn"].as_str().filter(|v| !v.is_empty() && *v != "-")?.to_string()))).collect())
            .unwrap_or_default(),
    })
}

pub fn lcsc_offer(sku: &str) -> Result<(Offer, String)> {
    let p = lcsc_product(sku)?;
    Ok((p.offer, p.mpn))
}

/// What came back from importing a part, including anything approximated.
pub struct Imported {
    pub part: mantis_core::parts::Part,
    pub footprint: mantis_core::footprint::Footprint,
    pub notes: Vec<String>,
}

fn normalize_lcsc(code: &str) -> Result<String> {
    let c = code.trim().to_uppercase();
    let c = if c.starts_with('C') { c } else { format!("C{c}") };
    if c.len() < 2 || !c[1..].chars().all(|ch| ch.is_ascii_digit()) {
        anyhow::bail!("`{code}` is not an LCSC part number (they look like C25744)");
    }
    Ok(c)
}

/// Fetch any LCSC part with its footprint, pin table, price ladder and stock.
/// The footprint and pins come from the EasyEDA library LCSC maintains for
/// assembly; price and stock come from LCSC's product page.
pub fn import_part(code: &str) -> Result<Imported> {
    let sku = normalize_lcsc(code)?;
    let url = format!("https://easyeda.com/api/products/{sku}/components?version=6.4.19.5");
    let v: serde_json::Value = agent().get(&url).call().with_context(|| format!("EasyEDA lookup for {sku}"))?.into_json()?;
    let result = v.get("result").filter(|r| r.is_object()).with_context(|| format!("{sku} has no symbol or footprint in the EasyEDA library"))?;
    let (mut part, footprint, notes, pose) = mantis_core::easyeda::parse(result, &sku, &today())?;
    let mut notes = notes.notes;
    // Seat the real CAD model, which also gives the part's true height.
    match pose {
        Some(pose) => match crate::models::load_mesh(&pose.id, true) {
            Ok(mesh) => {
                let fit = mantis_core::model3d::fit(&mesh, &pose, &footprint);
                part.body.size[2] = mantis_core::geom::mm(fit.height as f64);
                if fit.pads_matched * 2 < fit.pads_total {
                    notes.push(format!("3D model lines up with only {} of {} pads; its position may be off", fit.pads_matched, fit.pads_total));
                }
                part.sources.push(format!("EasyEDA 3D model {} (height {:.2} mm)", pose.id, fit.height));
                part.model = Some(fit.model);
            }
            Err(e) => notes.push(format!("no 3D model: {e:#}")),
        },
        None => notes.push("the library has no 3D model for this part; drawn as a block of assumed height".into()),
    }
    match lcsc_product(&sku) {
        Ok(p) => {
            if !p.mpn.is_empty() {
                part.mpn = p.mpn.clone();
            }
            if !p.manufacturer.is_empty() {
                part.manufacturer = p.manufacturer;
            }
            if !p.description.is_empty() {
                part.description = p.description;
            }
            if !p.package.is_empty() {
                part.package = p.package;
            }
            part.attrs = mantis_core::easyeda::passive_attrs(&part.prefix, &part.description);
            // Passives read better by value than by part number.
            part.value = match part.prefix.as_str() {
                "R" | "C" | "L" => part.description.split_whitespace().next().unwrap_or(&p.mpn).to_string(),
                _ => p.mpn,
            };
            part.datasheet = p.datasheet;
            part.specs = p.specs;
            part.sources.push(format!("LCSC product data for {sku}, read {}", today()));
            part.offers = vec![p.offer];
        }
        Err(e) => notes.push(format!("no price or stock: {e:#}")),
    }
    Ok(Imported { part, footprint, notes })
}

/// Give parts imported by an older build what newer imports carry: the CAD
/// model, true height, parameter table and datasheet link. Pin tables and
/// roles are left exactly as they are. Returns the updated parts.
pub fn upgrade_parts(board: &Board) -> Vec<mantis_core::parts::Part> {
    let mut out = Vec::new();
    for part in board.parts.values() {
        let from_library = board.footprints.get(&part.footprint).is_some_and(|f| f.source.starts_with("EasyEDA"));
        let Some(sku) = part.offers.iter().find(|o| o.distributor == "LCSC").map(|o| o.sku.clone()) else { continue };
        if !from_library || (part.model.is_some() && part.datasheet.is_some()) {
            continue;
        }
        let Ok(fresh) = import_part(&sku) else { continue };
        if fresh.part.footprint != part.footprint {
            continue;
        }
        let mut p = part.clone();
        if p.model.is_none() && fresh.part.model.is_some() {
            p.model = fresh.part.model;
            p.body = fresh.part.body;
            p.sources.extend(fresh.part.sources.into_iter().filter(|s| s.starts_with("EasyEDA 3D model")));
        }
        if p.datasheet.is_none() {
            p.datasheet = fresh.part.datasheet;
        }
        if p.specs.is_empty() {
            p.specs = fresh.part.specs;
        }
        if p != *part {
            out.push(p);
        }
    }
    out
}

#[derive(Clone, Debug, Serialize)]
pub struct Refresh {
    pub mpn: String,
    pub ok: bool,
    pub detail: String,
}

/// Re-read every LCSC offer on the board. An offer is only replaced when the
/// distributor still lists the same manufacturer part number under that code.
pub fn refresh(board: &mut Board) -> Vec<Refresh> {
    let mut out = Vec::new();
    for part in board.parts.values_mut() {
        for offer in part.offers.iter_mut().filter(|o| o.distributor == "LCSC") {
            match lcsc_offer(&offer.sku) {
                Ok((fresh, mpn)) if mpn.eq_ignore_ascii_case(&part.mpn) => {
                    let detail = format!("{} in stock, ${:.4} each at {}", fresh.stock, fresh.unit_price(fresh.moq()).unwrap_or(0.0), fresh.moq());
                    *offer = fresh;
                    out.push(Refresh { mpn: part.mpn.clone(), ok: true, detail });
                }
                Ok((_, mpn)) => out.push(Refresh { mpn: part.mpn.clone(), ok: false, detail: format!("LCSC {} is now {mpn}, not {}", offer.sku, part.mpn) }),
                Err(e) => out.push(Refresh { mpn: part.mpn.clone(), ok: false, detail: format!("{e:#}") }),
            }
        }
    }
    out
}

#[derive(Clone, Debug, Serialize)]
pub struct Found {
    pub lcsc: String,
    pub mpn: String,
    pub package: String,
    pub description: String,
    pub stock: Option<i64>,
    pub price: Option<f64>,
}

/// Search the LCSC catalogue. Two public indexes are asked and merged, because
/// each is good at something different: JLCPCB's own search matches part
/// numbers, and the open jlcsearch index matches descriptive words.
pub fn search_catalog(query: &str, limit: usize) -> Result<Vec<Found>> {
    let by_number = search_jlcpcb(query, limit);
    let by_words = search_jlcsearch(query, limit);
    if let (Err(e), Err(_)) = (&by_number, &by_words) {
        anyhow::bail!("catalogue search failed: {e:#}");
    }
    let mut out: Vec<Found> = Vec::new();
    for f in by_number.unwrap_or_default().into_iter().chain(by_words.unwrap_or_default()) {
        if !out.iter().any(|o| o.lcsc == f.lcsc) {
            out.push(f);
        }
    }
    // In-stock parts first; a part nobody stocks cannot be assembled.
    out.sort_by_key(|f| f.stock.unwrap_or(0) <= 0);
    out.truncate(limit);
    Ok(out)
}

fn search_jlcsearch(query: &str, limit: usize) -> Result<Vec<Found>> {
    let v: serde_json::Value = agent()
        .get("https://jlcsearch.tscircuit.com/api/search")
        .query("q", query)
        .query("limit", &limit.to_string())
        .query("full", "true")
        .call()
        .context("catalogue search")?
        .into_json()?;
    Ok(v["components"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|c| Found {
                    lcsc: format!("C{}", c["lcsc"]),
                    mpn: c["mfr"].as_str().unwrap_or_default().to_string(),
                    package: c["package"].as_str().unwrap_or_default().to_string(),
                    description: c["description"].as_str().unwrap_or_default().to_string(),
                    stock: c["stock"].as_i64(),
                    price: c["price"].as_f64(),
                })
                .collect()
        })
        .unwrap_or_default())
}

fn search_jlcpcb(query: &str, limit: usize) -> Result<Vec<Found>> {
    let v: serde_json::Value = agent()
        .post("https://jlcpcb.com/api/overseas-pcb-order/v1/shoppingCart/smtGood/selectSmtComponentList")
        .send_json(serde_json::json!({"keyword": query, "currentPage": 1, "pageSize": limit * 2, "searchSource": "search", "componentAttributes": []}))
        .context("catalogue search")?
        .into_json()?;
    Ok(v["data"]["componentPageInfo"]["list"]
        .as_array()
        .map(|a| {
            a.iter()
                // Codes starting C99 are placeholders for customer-supplied parts, not stock.
                .filter(|c| c["componentCode"].as_str().is_some_and(|code| !code.starts_with("C99")))
                .map(|c| Found {
                    lcsc: c["componentCode"].as_str().unwrap_or_default().to_string(),
                    mpn: c["componentModelEn"].as_str().unwrap_or_default().to_string(),
                    package: c["componentSpecificationEn"].as_str().unwrap_or_default().to_string(),
                    description: c["describe"].as_str().unwrap_or_default().to_string(),
                    stock: c["stockCount"].as_i64(),
                    price: c["componentPrices"][0]["productPrice"].as_f64(),
                })
                .collect()
        })
        .unwrap_or_default())
}

/// Send a Gerber zip to PCBWay's cart, the way their KiCad plugin does.
/// Returns the URL that opens the pre-filled order page. This uploads the
/// design to PCBWay, so only call it when the user asks to order.
pub fn upload_to_pcbway(zip_path: &std::path::Path, width_mm: f64, height_mm: f64, layers: u32) -> Result<String> {
    let data = std::fs::read(zip_path)?;
    let boundary = "----MantisBoundary7MA4YWxkTrZu0gW";
    let mut body = Vec::new();
    for (k, v) in [("boardWidth", format!("{width_mm}")), ("boardHeight", format!("{height_mm}")), ("boardLayer", layers.to_string())] {
        body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes());
    }
    let fname = zip_path.file_name().and_then(|f| f.to_str()).unwrap_or("gerbers.zip");
    body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"upload[file]\"; filename=\"{fname}\"\r\nContent-Type: application/zip\r\n\r\n").as_bytes());
    body.extend(&data);
    body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    let v: serde_json::Value = agent()
        .post("https://www.pcbway.com/Common/KiCadUpFile/")
        .set("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .send_bytes(&body)
        .context("uploading to PCBWay")?
        .into_json()?;
    v["redirect"].as_str().map(String::from).with_context(|| format!("PCBWay did not return an order link: {v}"))
}
