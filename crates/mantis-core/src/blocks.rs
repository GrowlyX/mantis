//! Circuit blocks: parameterised, proven sub-circuits.
//!
//! Claude composes these instead of drawing circuits. Each block places real
//! parts with a local layout and wires them to named nets, and every
//! component records why it is there.

use crate::board::{Block, Board, NetKind};
use crate::geom::Pt;
use crate::parts::Library;
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

pub struct BlockInfo {
    pub kind: &'static str,
    pub summary: &'static str,
    /// JSON object describing each parameter and its default.
    pub params: Value,
}

pub fn catalog() -> Vec<BlockInfo> {
    vec![
        BlockInfo {
            kind: "usb_c_power",
            summary: "USB-C receptacle as a 5 V sink: 5.1k pull-downs on CC1/CC2, VBUS and USB 2.0 data broken out. Origin is the connector; its mouth faces -Y, so place it 3.65 mm above the bottom edge.",
            params: json!({"vbus": "VBUS", "gnd": "GND", "dp": "USB_DP", "dm": "USB_DM"}),
        },
        BlockInfo {
            kind: "ldo_3v3",
            summary: "AP2112K 3.3 V 600 mA LDO with the datasheet's 1 uF input and output capacitors. Enable is tied to the input.",
            params: json!({"vin": "VBUS", "vout": "+3V3", "gnd": "GND"}),
        },
        BlockInfo {
            kind: "esp32_c3_module",
            summary: "ESP32-C3-WROOM-02 module with decoupling, EN reset RC, strapping pull-ups on IO2/IO8/IO9, BOOT and RESET buttons, and native USB on IO18/IO19. GPIOs appear as nets IO0..IO21. The antenna points +Y: put the module's top edge on the board edge (origin 13.1 mm below it).",
            params: json!({"v3": "+3V3", "gnd": "GND", "dp": "USB_DP", "dm": "USB_DM"}),
        },
        BlockInfo {
            kind: "status_led",
            summary: "Red 0603 LED with a 1k series resistor, lit when the signal is high.",
            params: json!({"signal": "IO10", "gnd": "GND"}),
        },
        BlockInfo {
            kind: "pin_header_1x6",
            summary: "Six-pin 2.54 mm header. Pin 1 is at the origin and the rest run toward -Y. Use an empty string for an unconnected pin.",
            params: json!({"nets": ["+3V3", "GND", "IO4", "IO5", "IO6", "IO7"]}),
        },
    ]
}

fn s(v: &Value, key: &str, default: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or(default).to_string()
}

struct Ctx<'a> {
    board: &'a mut Board,
    lib: &'a Library,
    origin: Pt,
    id: String,
}

impl Ctx<'_> {
    fn place(&mut self, mpn: &str, dx: f64, dy: f64, rot: i32, conns: &[(&str, &str)], why: &str) -> Result<String> {
        let pos = self.origin.add(Pt::mm(dx, dy));
        let id = self.id.clone();
        self.board.add_component(self.lib, mpn, pos, rot, conns, Some(&id), why)
    }
    fn rail(&mut self, net: &str, volts: f64) {
        self.board.ensure_net(net, NetKind::Power, Some(volts));
    }
    fn ground(&mut self, net: &str) {
        self.board.ensure_net(net, NetKind::Ground, Some(0.0));
    }
}

/// Instantiate a block at `origin`. Returns the new block's id.
pub fn add_block(board: &mut Board, lib: &Library, kind: &str, params: &Value, origin: Pt, why: &str) -> Result<String> {
    let n = board.blocks.iter().filter(|b| b.kind == kind).count() + 1;
    let id = format!("{kind}_{n}");
    let before = board.components.len();
    let mut cx = Ctx { board, lib, origin, id: id.clone() };
    let result = match kind {
        "usb_c_power" => usb_c_power(&mut cx, params),
        "ldo_3v3" => ldo_3v3(&mut cx, params),
        "esp32_c3_module" => esp32_c3_module(&mut cx, params),
        "status_led" => status_led(&mut cx, params),
        "pin_header_1x6" => pin_header(&mut cx, params),
        other => Err(anyhow::anyhow!("unknown block kind {other}")),
    };
    if let Err(e) = result {
        // A half-built block would leave dangling parts behind.
        board.components.truncate(before);
        return Err(e);
    }
    board.blocks.push(Block { id: id.clone(), kind: kind.to_string(), params: params.clone(), origin, why: why.to_string() });
    Ok(id)
}

pub fn remove_block(board: &mut Board, id: &str) -> Result<usize> {
    if !board.blocks.iter().any(|b| b.id == id) {
        bail!("no block {id}");
    }
    let before = board.components.len();
    board.components.retain(|c| c.block.as_deref() != Some(id));
    board.blocks.retain(|b| b.id != id);
    board.clear_routing();
    Ok(before - board.components.len())
}

fn usb_c_power(cx: &mut Ctx, p: &Value) -> Result<()> {
    let (vbus, gnd) = (s(p, "vbus", "VBUS"), s(p, "gnd", "GND"));
    let (dp, dm) = (s(p, "dp", "USB_DP"), s(p, "dm", "USB_DM"));
    let (cc1, cc2) = (format!("{}.CC1", cx.id), format!("{}.CC2", cx.id));
    cx.rail(&vbus, 5.0);
    cx.ground(&gnd);
    cx.place(
        "TYPE-C-31-M-12", 0.0, 0.0, 0,
        &[("VBUS", &vbus), ("GND", &gnd), ("SHIELD", &gnd), ("CC1", &cc1), ("CC2", &cc2), ("D+", &dp), ("D-", &dm)],
        "USB-C receptacle: 5 V input and USB 2.0 data. Both D+ and both D- contacts are joined so the plug works either way up.",
    )?;
    let why = "5.1k pull-down on CC: tells a USB-C source this is a sink so it turns VBUS on (USB Type-C spec, Rd).";
    cx.place("0402WGF5101TCE", -3.6, 7.0, 0, &[("1", &gnd), ("2", &cc1)], why)?;
    cx.place("0402WGF5101TCE", 4.1, 7.0, 180, &[("1", &gnd), ("2", &cc2)], why)?;
    Ok(())
}

fn ldo_3v3(cx: &mut Ctx, p: &Value) -> Result<()> {
    let (vin, vout, gnd) = (s(p, "vin", "VBUS"), s(p, "vout", "+3V3"), s(p, "gnd", "GND"));
    cx.rail(&vin, 5.0);
    cx.rail(&vout, 3.3);
    cx.ground(&gnd);
    cx.place(
        "AP2112K-3.3TRG1", 0.0, 0.0, 0,
        &[("VIN", &vin), ("EN", &vin), ("GND", &gnd), ("VOUT", &vout)],
        "3.3 V regulator. Enable is tied to the input so it runs whenever power is present.",
    )?;
    cx.place("CL10A105KB8NNNC", -3.3, 0.5, 90, &[("2", &vin), ("1", &gnd)], "LDO input capacitor: the AP2112 datasheet asks for 1 uF ceramic close to VIN.")?;
    cx.place("CL10A105KB8NNNC", 3.3, 0.5, 90, &[("2", &vout), ("1", &gnd)], "LDO output capacitor: the AP2112 datasheet asks for 1 uF ceramic for stability.")?;
    Ok(())
}

fn esp32_c3_module(cx: &mut Ctx, p: &Value) -> Result<()> {
    let (v3, gnd) = (s(p, "v3", "+3V3"), s(p, "gnd", "GND"));
    let (dp, dm) = (s(p, "dp", "USB_DP"), s(p, "dm", "USB_DM"));
    cx.rail(&v3, 3.3);
    cx.ground(&gnd);
    let mut conns: Vec<(&str, &str)> = vec![("3V3", &v3), ("GND", &gnd), ("EN", "EN"), ("IO18", &dm), ("IO19", &dp)];
    for io in ["IO0", "IO1", "IO2", "IO3", "IO4", "IO5", "IO6", "IO7", "IO8", "IO9", "IO10", "IO20", "IO21"] {
        conns.push((io, io));
    }
    cx.place(
        "ESP32-C3-WROOM-02-N4", 0.0, 0.0, 0, &conns,
        "The microcontroller: RISC-V ESP32-C3 with Wi-Fi and Bluetooth LE. Native USB on IO18 (D-) and IO19 (D+).",
    )?;
    cx.place("CL21A106KAYNNNE", -12.2, 5.0, 90, &[("2", &v3), ("1", &gnd)], "Bulk decoupling at the module supply pin (Espressif hardware design guidelines: 10 uF).")?;
    cx.place("CL05B104KO5NNNC", -10.6, 5.0, 90, &[("2", &v3), ("1", &gnd)], "High-frequency decoupling at the module supply pin (Espressif hardware design guidelines: 0.1 uF).")?;
    cx.place("0402WGF1002TCE", -11.4, 2.7, 0, &[("1", &v3), ("2", "EN")], "EN pull-up. With the 1 uF capacitor it delays enable until the supply is stable.")?;
    cx.place("CL10A105KB8NNNC", -11.6, 1.2, 0, &[("1", &gnd), ("2", "EN")], "EN delay capacitor (Espressif recommends R = 10k, C = 1 uF).")?;
    cx.place("0402WGF1002TCE", -11.4, -3.0, 0, &[("1", &v3), ("2", "IO8")], "IO8 strapping pull-up: must be high for download boot.")?;
    cx.place("0402WGF1002TCE", -11.4, -4.5, 0, &[("1", &v3), ("2", "IO9")], "IO9 strapping pull-up: boots from flash unless BOOT is held.")?;
    cx.place("0402WGF1002TCE", 11.4, 3.0, 180, &[("1", &v3), ("2", "IO2")], "IO2 strapping pull-up: must be high at reset.")?;
    cx.place("TS-1187A-B-A-B", -9.0, -11.6, 0, &[("A", "IO9"), ("B", &gnd)], "BOOT button: hold while resetting to enter USB download mode.")?;
    cx.place("TS-1187A-B-A-B", 9.0, -11.6, 0, &[("A", "EN"), ("B", &gnd)], "RESET button: pulls EN low.")?;
    Ok(())
}

fn status_led(cx: &mut Ctx, p: &Value) -> Result<()> {
    let (signal, gnd) = (s(p, "signal", "IO10"), s(p, "gnd", "GND"));
    let mid = format!("{}.A", cx.id);
    cx.ground(&gnd);
    cx.place("0402WGF1001TCE", 0.0, 0.0, 0, &[("1", &signal), ("2", &mid)], "LED current limit: (3.3 V - 2.0 V) / 1k is about 1.3 mA.")?;
    cx.place("KT-0603R", 2.6, 0.0, 180, &[("A", &mid), ("K", &gnd)], "Status LED.")?;
    Ok(())
}

fn pin_header(cx: &mut Ctx, p: &Value) -> Result<()> {
    #[derive(Deserialize)]
    struct P {
        nets: Vec<String>,
    }
    let P { nets } = serde_json::from_value(p.clone()).map_err(|e| anyhow::anyhow!("pin_header_1x6 params: {e}"))?;
    if nets.len() != 6 {
        bail!("pin_header_1x6 needs exactly 6 nets, got {}", nets.len());
    }
    let names = ["1", "2", "3", "4", "5", "6"];
    let conns: Vec<(&str, &str)> = names.iter().zip(&nets).filter(|(_, n)| !n.is_empty()).map(|(p, n)| (*p, n.as_str())).collect();
    cx.place("ZX-PZ2.54-1-6PZZ", 0.0, 0.0, 0, &conns, "Breakout header.")?;
    Ok(())
}

/// The reference design: a USB-C powered ESP32-C3 board, 34 x 50 mm.
pub fn demo_board(lib: &Library) -> Result<Board> {
    let mut b = Board::new("ESP32-C3 USB-C dev board", 34.0, 50.0);
    b.intent.purpose = "USB-C powered ESP32-C3 Wi-Fi/BLE development board with breakout headers".into();
    b.intent.requirements = vec![
        "Powered and programmed over USB-C".into(),
        "3.3 V rail for the module, up to 500 mA".into(),
        "BOOT and RESET buttons, one status LED".into(),
        "Twelve header pins: power, ground and GPIO".into(),
    ];
    let j = |v: Value| v;
    add_block(&mut b, lib, "usb_c_power", &j(json!({})), Pt::mm(17.0, 3.65), "5 V input and USB data")?;
    add_block(&mut b, lib, "ldo_3v3", &j(json!({})), Pt::mm(17.0, 15.5), "3.3 V rail for the module")?;
    add_block(&mut b, lib, "esp32_c3_module", &j(json!({})), Pt::mm(17.0, 36.9), "Microcontroller and radio")?;
    add_block(&mut b, lib, "status_led", &j(json!({"signal": "IO10"})), Pt::mm(24.5, 17.5), "User-visible status")?;
    add_block(&mut b, lib, "pin_header_1x6", &j(json!({"nets": ["+3V3", "GND", "IO4", "IO5", "IO6", "IO7"]})), Pt::mm(2.0, 42.5), "Left breakout")?;
    add_block(&mut b, lib, "pin_header_1x6", &j(json!({"nets": ["VBUS", "GND", "IO0", "IO1", "IO3", "IO21"]})), Pt::mm(32.0, 42.5), "Right breakout")?;
    b.record("mantis", "demo_board", json!({"blocks": b.blocks.len(), "components": b.components.len()}));
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_board_builds_and_round_trips() {
        let lib = Library::builtin();
        let b = demo_board(&lib).unwrap();
        assert_eq!(b.blocks.len(), 6);
        assert_eq!(b.components.len(), 20);
        assert!(b.nets["GND"].kind == NetKind::Ground);
        assert_eq!(b.nets["+3V3"].voltage, Some(3.3));
        let text = b.to_json().unwrap();
        let back: Board = serde_json::from_str(&text).unwrap();
        assert_eq!(back, b);
    }

    #[test]
    fn failed_block_leaves_nothing_behind() {
        let lib = Library::builtin();
        let mut b = Board::new("t", 20.0, 20.0);
        assert!(add_block(&mut b, &lib, "pin_header_1x6", &json!({"nets": ["A"]}), Pt::mm(5.0, 15.0), "").is_err());
        assert!(b.components.is_empty() && b.blocks.is_empty());
    }
}
