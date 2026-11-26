//! Part library: orderable parts with pins, limits, 3D bodies and supply data.
//!
//! PCBWay has no parts catalogue of its own. Its turnkey assembly sources each
//! BOM line by manufacturer part number from distributors, so a part is
//! "PCBWay compatible" when it has a real MPN that a distributor stocks. Every
//! part here carries at least one such offer with the price ladder that was
//! live when it was fetched; `mantis-fab::pricing` refreshes them.

use crate::footprint::{self, Footprint};
use crate::geom::{Nm, mm};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PinKind {
    /// Needs a supply: the net must also have a `PowerSource`.
    PowerIn,
    /// Drives a rail: regulator outputs and connector supply pins.
    PowerSource,
    Input,
    Output,
    Io,
    Passive,
    /// Must stay unconnected.
    Nc,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PinDef {
    /// Footprint pad name this pin lands on.
    pub pad: String,
    pub name: String,
    pub kind: PinKind,
    /// Alternate functions, from the vendor pin table.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<String>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mount {
    Smd,
    Tht,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BodyStyle {
    Resistor,
    Capacitor,
    Led,
    Ic,
    Module,
    UsbC,
    Header,
    Switch,
    /// Plain block, for parts imported without a body model.
    Box,
}

/// Simple 3D body: a box of `size`, centred at `offset` from the footprint origin.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Body {
    pub style: BodyStyle,
    pub size: [Nm; 3],
    pub offset: [Nm; 2],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub distributor: String,
    pub sku: String,
    pub stock: i64,
    /// (minimum quantity, unit price in USD), ascending by quantity.
    pub breaks: Vec<(u32, f64)>,
    /// ISO date the ladder was read.
    pub fetched: String,
    pub url: String,
}

impl Offer {
    pub fn unit_price(&self, qty: u32) -> Option<f64> {
        let first = self.breaks.first()?;
        Some(self.breaks.iter().rev().find(|b| b.0 <= qty).unwrap_or(first).1)
    }

    /// Smallest quantity the distributor sells.
    pub fn moq(&self) -> u32 {
        self.breaks.first().map_or(1, |b| b.0)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pull {
    Up,
    Down,
}

/// A boot-strap requirement: `pin` must be pulled as stated at reset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Strap {
    pub pin: String,
    pub pull: Pull,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Part {
    pub mpn: String,
    pub manufacturer: String,
    pub description: String,
    /// Short value shown on the board and in the BOM, e.g. `10k` or `100nF`.
    pub value: String,
    pub prefix: String,
    pub package: String,
    pub footprint: String,
    pub mount: Mount,
    pub pins: Vec<PinDef>,
    pub body: Body,
    pub offers: Vec<Offer>,
    /// Electrical facts used by checks: `vin_max`, `vout`, `iout_max`, `i_load`, `vf`.
    #[serde(default)]
    pub attrs: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub straps: Vec<Strap>,
    /// Where the pin table and limits came from.
    pub sources: Vec<String>,
    /// CAD model and how it sits on the footprint, when one is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<crate::model3d::ModelRef>,
    /// The distributor's parameter table (ratings, sizes), as text.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub specs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datasheet: Option<String>,
}

impl Part {
    pub fn pin(&self, name_or_pad: &str) -> Option<&PinDef> {
        self.pins.iter().find(|p| p.name == name_or_pad || p.pad == name_or_pad)
    }

    /// Every pad carrying the named pin (a ground pin often has several).
    pub fn pads_of(&self, name_or_pad: &str) -> Vec<&str> {
        self.pins.iter().filter(|p| p.name == name_or_pad || p.pad == name_or_pad).map(|p| p.pad.as_str()).collect()
    }

    pub fn best_offer(&self) -> Option<&Offer> {
        self.offers.iter().filter(|o| o.stock > 0).min_by(|a, b| {
            a.unit_price(1).unwrap_or(f64::MAX).total_cmp(&b.unit_price(1).unwrap_or(f64::MAX))
        })
    }

    pub fn attr(&self, k: &str) -> Option<f64> {
        self.attrs.get(k).copied()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Library {
    pub parts: BTreeMap<String, Part>,
    pub footprints: BTreeMap<String, Footprint>,
}

impl Library {
    pub fn builtin() -> Library {
        let footprints = footprint::builtin().into_iter().map(|f| (f.name.clone(), f)).collect();
        let parts = seed().into_iter().map(|p| (p.mpn.clone(), p)).collect();
        Library { parts, footprints }
    }

    pub fn part(&self, mpn: &str) -> Option<&Part> {
        self.parts.get(mpn)
    }

    /// Case-insensitive search over MPN, value, description and package.
    pub fn search(&self, query: &str) -> Vec<&Part> {
        let terms: Vec<String> = query.to_lowercase().split_whitespace().map(String::from).collect();
        self.parts
            .values()
            .filter(|p| {
                let hay = format!("{} {} {} {} {}", p.mpn, p.value, p.description, p.package, p.manufacturer).to_lowercase();
                terms.iter().all(|t| hay.contains(t))
            })
            .collect()
    }
}

fn pin(pad: &str, name: &str, kind: PinKind) -> PinDef {
    PinDef { pad: pad.into(), name: name.into(), kind, functions: vec![] }
}

fn io(pad: &str, name: &str, functions: &[&str]) -> PinDef {
    PinDef { pad: pad.into(), name: name.into(), kind: PinKind::Io, functions: functions.iter().map(|s| s.to_string()).collect() }
}

fn lcsc(sku: &str, stock: i64, breaks: &[(u32, f64)]) -> Vec<Offer> {
    vec![Offer {
        distributor: "LCSC".into(),
        sku: sku.into(),
        stock,
        breaks: breaks.to_vec(),
        fetched: "2026-11-26".into(),
        url: format!("https://www.lcsc.com/product-detail/{sku}.html"),
    }]
}

fn body(style: BodyStyle, x: f64, y: f64, z: f64) -> Body {
    Body { style, size: [mm(x), mm(y), mm(z)], offset: [0, 0] }
}

fn attrs(kv: &[(&str, f64)]) -> BTreeMap<String, f64> {
    kv.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

#[allow(clippy::too_many_arguments)]
fn passive(mpn: &str, mfr: &str, desc: &str, value: &str, prefix: &str, package: &str, fp: &str, b: Body, offers: Vec<Offer>, a: &[(&str, f64)]) -> Part {
    Part {
        mpn: mpn.into(),
        manufacturer: mfr.into(),
        description: desc.into(),
        value: value.into(),
        prefix: prefix.into(),
        package: package.into(),
        footprint: fp.into(),
        mount: Mount::Smd,
        pins: vec![pin("1", "1", PinKind::Passive), pin("2", "2", PinKind::Passive)],
        body: b,
        offers,
        attrs: attrs(a),
        model: None,
        specs: BTreeMap::new(),
        datasheet: None,
        straps: vec![],
        sources: vec![format!("LCSC product data for {mpn}, read 2026-11-26")],
    }
}

/// The seed catalogue. Stock and price ladders are LCSC's, read on the date in each offer.
fn seed() -> Vec<Part> {
    use BodyStyle::*;
    use PinKind::*;
    let r0402 = body(Resistor, 1.0, 0.5, 0.35);
    let mut parts = vec![
        passive("0402WGF5101TCE", "UNI-ROYAL", "5.1kΩ ±1% 62.5mW thick film resistor", "5.1k", "R", "0402", "R_0402_1005Metric", r0402,
            lcsc("C25905", 1_913_100, &[(100, 0.0014), (1000, 0.0011), (3000, 0.0009), (10000, 0.0008)]), &[("ohms", 5100.0)]),
        passive("0402WGF1002TCE", "UNI-ROYAL", "10kΩ ±1% 62.5mW thick film resistor", "10k", "R", "0402", "R_0402_1005Metric", r0402,
            lcsc("C25744", 9_410_100, &[(100, 0.0009), (1000, 0.0007), (3000, 0.0006), (10000, 0.0005)]), &[("ohms", 10000.0)]),
        passive("0402WGF1001TCE", "UNI-ROYAL", "1kΩ ±1% 62.5mW thick film resistor", "1k", "R", "0402", "R_0402_1005Metric", r0402,
            lcsc("C11702", 11_799_600, &[(100, 0.0011), (1000, 0.0008), (3000, 0.0007), (10000, 0.0006)]), &[("ohms", 1000.0)]),
        passive("CL05B104KO5NNNC", "Samsung Electro-Mechanics", "100nF ±10% 16V X7R ceramic capacitor", "100nF", "C", "0402", "C_0402_1005Metric",
            body(Capacitor, 1.0, 0.5, 0.5), lcsc("C1525", 545_000, &[(100, 0.0029), (1000, 0.0023), (3000, 0.0019), (10000, 0.0017)]),
            &[("farads", 100e-9), ("v_max", 16.0)]),
        passive("CL10A105KB8NNNC", "Samsung Electro-Mechanics", "1µF ±10% 50V X5R ceramic capacitor", "1uF", "C", "0603", "C_0603_1608Metric",
            body(Capacitor, 1.6, 0.8, 0.8), lcsc("C15849", 705_900, &[(50, 0.0137), (500, 0.0107), (1500, 0.0094), (4000, 0.0084)]),
            &[("farads", 1e-6), ("v_max", 50.0)]),
        passive("CL21A106KAYNNNE", "Samsung Electro-Mechanics", "10µF ±10% 25V X5R ceramic capacitor", "10uF", "C", "0805", "C_0805_2012Metric",
            body(Capacitor, 2.0, 1.25, 1.25), lcsc("C15850", 1_600_460, &[(20, 0.0309), (200, 0.0232), (600, 0.0197), (2000, 0.0172)]),
            &[("farads", 10e-6), ("v_max", 25.0)]),
    ];

    let mut led = passive("KT-0603R", "Hubei KENTO Elec", "Red 645nm indicator LED, 2.4V max forward", "Red", "D", "0603", "LED_0603_1608Metric",
        body(Led, 1.6, 0.8, 0.6), lcsc("C2286", 5_918_900, &[(100, 0.0077), (1000, 0.0059), (4000, 0.0046), (8000, 0.004)]),
        &[("vf", 2.0), ("if_max", 0.02)]);
    led.pins = vec![pin("1", "K", Passive), pin("2", "A", Passive)];
    led.sources.push("KiCad LED_0603 footprint: pad 1 is the cathode".into());
    parts.push(led);

    parts.push(Part {
        mpn: "TS-1187A-B-A-B".into(),
        manufacturer: "XKB Connection".into(),
        description: "Tactile switch SPST 160gf, 5.1 x 5.1 mm, 1.5 mm high".into(),
        value: "TS-1187A".into(),
        prefix: "SW".into(),
        package: "SMD-4P 5.1x5.1mm".into(),
        footprint: "SW_Push_1P1T_XKB_TS-1187A".into(),
        mount: Mount::Smd,
        pins: vec![pin("1", "A", Passive), pin("2", "B", Passive)],
        body: body(Switch, 5.1, 5.1, 1.5),
        offers: lcsc("C318884", 333_420, &[(20, 0.0198), (200, 0.0151), (600, 0.013), (4000, 0.0112)]),
        attrs: attrs(&[]),
        model: None,
        specs: BTreeMap::new(),
        datasheet: None,
        straps: vec![],
        sources: vec!["LCSC product data for TS-1187A-B-A-B, read 2026-11-26".into()],
    });

    parts.push(Part {
        mpn: "ZX-PZ2.54-1-6PZZ".into(),
        manufacturer: "Megastar".into(),
        description: "Pin header, 6 position, 2.54 mm pitch, single row, through hole".into(),
        value: "1x6".into(),
        prefix: "J".into(),
        package: "THT P=2.54mm".into(),
        footprint: "PinHeader_1x06_P2.54mm_Vertical".into(),
        mount: Mount::Tht,
        pins: (1..=6).map(|i| pin(&i.to_string(), &i.to_string(), Passive)).collect(),
        // Six positions run downward from pin 1 at the footprint origin.
        body: Body { style: Header, size: [mm(2.54), mm(15.24), mm(8.5)], offset: [0, mm(-6.35)] },
        offers: lcsc("C7501264", 6_800, &[(10, 0.0314), (100, 0.0291), (300, 0.028), (2000, 0.0272)]),
        attrs: attrs(&[]),
        model: None,
        specs: BTreeMap::new(),
        datasheet: None,
        straps: vec![],
        sources: vec!["LCSC product data for ZX-PZ2.54-1-6PZZ, read 2026-11-26".into()],
    });

    parts.push(Part {
        mpn: "TYPE-C-31-M-12".into(),
        manufacturer: "Korean Hroparts Elec".into(),
        description: "USB Type-C receptacle, 16 position, USB 2.0, surface mount with through-hole shell".into(),
        value: "USB-C".into(),
        prefix: "J".into(),
        package: "SMD 16P".into(),
        footprint: "USB_C_Receptacle_HRO_TYPE-C-31-M-12".into(),
        mount: Mount::Smd,
        pins: vec![
            pin("A1", "GND", PowerSource), pin("B1", "GND", PowerSource), pin("A12", "GND", PowerSource), pin("B12", "GND", PowerSource),
            pin("A4", "VBUS", PowerSource), pin("B4", "VBUS", PowerSource), pin("A9", "VBUS", PowerSource), pin("B9", "VBUS", PowerSource),
            pin("A5", "CC1", Io), pin("B5", "CC2", Io),
            pin("A6", "D+", Io), pin("B6", "D+", Io), pin("A7", "D-", Io), pin("B7", "D-", Io),
            pin("A8", "SBU1", Io), pin("B8", "SBU2", Io),
            pin("SH", "SHIELD", Passive),
        ],
        body: Body { style: UsbC, size: [mm(8.94), mm(7.3), mm(3.16)], offset: [0, 0] },
        offers: lcsc("C165948", 388_210, &[(5, 0.1888), (50, 0.149), (150, 0.1296), (1000, 0.1051)]),
        attrs: attrs(&[("v_max", 20.0), ("i_max", 3.0)]),
        model: None,
        specs: BTreeMap::new(),
        datasheet: None,
        straps: vec![],
        sources: vec![
            "KiCad symbol Connector:USB_C_Receptacle_USB2.0_16P (pin names by contact)".into(),
            "LCSC product data for TYPE-C-31-M-12, read 2026-11-26".into(),
        ],
    });

    parts.push(Part {
        mpn: "AP2112K-3.3TRG1".into(),
        manufacturer: "Diodes Incorporated".into(),
        description: "600 mA low-dropout regulator, 3.3 V fixed, enable pin".into(),
        value: "AP2112K-3.3".into(),
        prefix: "U".into(),
        package: "SOT-23-5".into(),
        footprint: "SOT-23-5".into(),
        mount: Mount::Smd,
        pins: vec![pin("1", "VIN", PowerIn), pin("2", "GND", PowerIn), pin("3", "EN", Input), pin("4", "NC", Nc), pin("5", "VOUT", PowerSource)],
        body: body(Ic, 1.6, 2.9, 1.1),
        offers: lcsc("C51118", 8_700, &[(5, 0.1683), (50, 0.13), (150, 0.1113), (500, 0.0946)]),
        // Diodes AP2112 datasheet: VIN 2.5-6.0 V, IOUT 600 mA, dropout 250 mV at 600 mA.
        attrs: attrs(&[("vin_max", 6.0), ("vin_min", 2.5), ("vout", 3.3), ("iout_max", 0.6), ("dropout", 0.25)]),
        model: None,
        specs: BTreeMap::new(),
        datasheet: None,
        straps: vec![],
        sources: vec![
            "KiCad symbol Regulator_Linear:AP2112K-3.3 (pinout)".into(),
            "Diodes Inc. AP2112 datasheet (limits)".into(),
        ],
    });

    parts.push(Part {
        mpn: "ESP32-C3-WROOM-02-N4".into(),
        manufacturer: "Espressif".into(),
        description: "ESP32-C3 Wi-Fi + Bluetooth LE module, 4 MB flash, PCB antenna, RISC-V".into(),
        value: "ESP32-C3-WROOM-02".into(),
        prefix: "U".into(),
        package: "SMD 20x18mm".into(),
        footprint: "ESP32-C3-WROOM-02".into(),
        mount: Mount::Smd,
        pins: vec![
            pin("1", "3V3", PowerIn),
            pin("2", "EN", Input),
            io("3", "IO4", &["GPIO4", "ADC1_CH4", "FSPIHD", "MTMS"]),
            io("4", "IO5", &["GPIO5", "ADC2_CH0", "FSPIWP", "MTDI"]),
            io("5", "IO6", &["GPIO6", "FSPICLK", "MTCK"]),
            io("6", "IO7", &["GPIO7", "FSPID", "MTDO"]),
            io("7", "IO8", &["GPIO8"]),
            io("8", "IO9", &["GPIO9"]),
            pin("9", "GND", PowerIn),
            io("10", "IO10", &["GPIO10", "FSPICS0"]),
            io("11", "IO20", &["GPIO20", "U0RXD"]),
            io("12", "IO21", &["GPIO21", "U0TXD"]),
            io("13", "IO18", &["GPIO18", "USB_D-"]),
            io("14", "IO19", &["GPIO19", "USB_D+"]),
            io("15", "IO3", &["GPIO3", "ADC1_CH3"]),
            io("16", "IO2", &["GPIO2", "ADC1_CH2", "FSPIQ"]),
            io("17", "IO1", &["GPIO1", "ADC1_CH1", "XTAL_32K_N"]),
            io("18", "IO0", &["GPIO0", "ADC1_CH0", "XTAL_32K_P"]),
            pin("19", "GND", PowerIn),
        ],
        body: Body { style: Module, size: [mm(18.0), mm(20.0), mm(3.2)], offset: [0, mm(3.1)] },
        offers: lcsc("C2934560", 6_757, &[(1, 3.0731), (10, 2.6778), (30, 2.476), (100, 2.2064)]),
        // Espressif module datasheet: supply 3.0-3.6 V, and the supply should deliver 500 mA.
        attrs: attrs(&[("vin_max", 3.6), ("vin_min", 3.0), ("i_load", 0.5)]),
        model: None,
        specs: BTreeMap::new(),
        datasheet: None,
        straps: vec![
            Strap { pin: "IO2".into(), pull: Pull::Up, reason: "Strapping pin: must be high at reset to boot from flash".into() },
            Strap { pin: "IO8".into(), pull: Pull::Up, reason: "Strapping pin: must be high for download boot to work".into() },
            Strap { pin: "IO9".into(), pull: Pull::Up, reason: "Strapping pin: high boots from flash, low enters download mode".into() },
            Strap { pin: "EN".into(), pull: Pull::Up, reason: "Chip enable: must be pulled high, with an RC delay, to start".into() },
        ],
        sources: vec![
            "KiCad symbol RF_Module:ESP32-C3-WROOM-02 (pad numbering)".into(),
            "Espressif ESP32-C3-WROOM-02 datasheet (pin functions, strapping pins, supply)".into(),
        ],
    });
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_part_maps_onto_its_footprint() {
        let lib = Library::builtin();
        for p in lib.parts.values() {
            let fp = lib.footprints.get(&p.footprint).unwrap_or_else(|| panic!("{}: no footprint {}", p.mpn, p.footprint));
            for pd in &p.pins {
                assert!(fp.pads.iter().any(|x| x.name == pd.pad), "{}: pin {} has no pad {}", p.mpn, pd.name, pd.pad);
            }
            for pad in fp.pads.iter().filter(|x| x.has_copper()) {
                assert!(p.pins.iter().any(|pd| pd.pad == pad.name), "{}: pad {} has no pin", p.mpn, pad.name);
            }
            assert!(p.best_offer().is_some(), "{} has no stocked offer", p.mpn);
            assert!(!p.sources.is_empty());
        }
    }

    #[test]
    fn price_ladder_picks_the_right_break() {
        let lib = Library::builtin();
        let o = &lib.part("TYPE-C-31-M-12").unwrap().offers[0];
        assert_eq!(o.unit_price(1), Some(0.1888));
        assert_eq!(o.unit_price(50), Some(0.149));
        assert_eq!(o.unit_price(999), Some(0.1296));
        assert_eq!(o.moq(), 5);
    }
}
