//! The Slice form's overrides (PLAN §15.4), applied to a copy of the process profile.
//!
//! Each override is a typed field with a range check, written to a fixed Orca config key below.
//! There is no way to set any other key: the form can't name one, and [`SliceOptions`] can't
//! hold one. Keys and values are Orca's (`libslic3r/PrintConfig.cpp`; checked for 2.4.2 and again for
//! 2.5.1).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Profile;
use super::client::WorkerOptions;
use super::settings;

pub const LAYER_HEIGHT: (f64, f64) = (0.04, 1.0);
pub const WALLS: (u8, u8) = (1, 20);
pub const BRIM_WIDTH: (f64, f64) = (0.5, 30.0);
pub const PLATES: u32 = 64;
/// The worker's own limit (`slicer-worker` `orca::MAX_COPIES`).
pub const MAX_COPIES: u32 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Supports {
    Off,
    Normal,
    Tree,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Brim {
    Auto,
    Off,
    /// An outer brim this many millimetres wide.
    Width(f64),
}

/// One object on the plate, as the plate editor put it (the worker's `layout::Placed`): `x`/`y` in
/// mm on the bed is where the middle of its box goes, `rot` a unit quaternion `[w, x, y, z]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placed {
    /// Which of the model's objects; the same one may be there more than once.
    pub item: u32,
    pub x: f64,
    pub y: f64,
    pub rot: [f64; 4],
}

/// The worker's own limit (`slicer-worker` `layout::MAX_PLACED`).
pub const MAX_PLACED: usize = 64;

/// Reads the plate editor's layout. Whether everything is on the bed is the worker's to say.
pub fn parse_placement(raw: &str) -> Result<Vec<Placed>, String> {
    let placed: Vec<Placed> =
        serde_json::from_str(raw).map_err(|_| "The layout can't be read. Reload the page.".to_string())?;
    if placed.is_empty() {
        return Err("Put at least one object on the plate.".into());
    }
    if placed.len() > MAX_PLACED {
        return Err(format!("At most {MAX_PLACED} objects fit in one job."));
    }
    let usable = |p: &Placed| {
        let norm: f64 = p.rot.iter().map(|v| v * v).sum();
        p.x.abs() < 1e5 && p.y.abs() < 1e5 && (0.9..1.1).contains(&norm)
    };
    if !placed.iter().all(usable) {
        return Err("The layout can't be read. Reload the page.".into());
    }
    Ok(placed)
}

/// Reads where the plate editor has the prime tower: `[x, y]`, or nothing.
pub fn parse_tower(raw: &str) -> Result<Option<[f64; 2]>, String> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str::<[f64; 2]>(raw)
        .ok()
        .filter(|t| t.iter().all(|v| v.abs() < 1e5))
        .map(Some)
        .ok_or_else(|| "The layout can't be read. Reload the page.".into())
}

/// What a job was asked for. `None` means "as the process profile has it".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SliceOptions {
    pub layer_height: Option<f64>,
    pub infill: Option<u8>,
    pub walls: Option<u8>,
    pub supports: Option<Supports>,
    pub brim: Option<Brim>,
    /// The build plate (Orca's `curr_bed_type`), which picks the filament's bed temperatures.
    /// `None` is the machine profile's, else the printer's default.
    pub bed_type: Option<String>,
    pub arrange: bool,
    pub orient: bool,
    /// 3MF only: the project's own process and filament settings.
    pub project_settings: bool,
    /// 3MF only: which plate.
    pub plate: u32,
    /// Copies of the model on the plate (not for a 3MF, whose layout is the project's).
    pub copies: Option<u32>,
    /// The layout from the plate editor. It says everything `arrange`, `orient` and `copies` would.
    pub placement: Option<Vec<Placed>>,
    /// Where that layout has the prime tower's corner, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tower: Option<[f64; 2]>,
    /// The G-code's file name on the printer (from [`output_name`], decided at submit).
    pub output: Option<String>,
    /// The folder under `gcodes/` it goes to (the printer's setting at submit; `""` is the top
    /// level). `None` for jobs from before the setting: [`super::queue::DEFAULT_OUTPUT_DIR`].
    pub output_dir: Option<String>,
    /// For a draft: a file with this name on the printer may be replaced.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace: bool,
    /// A calibration print (the model is printpit's own test piece).
    pub calibration: Option<super::calibrate::Calibration>,
}

impl Default for SliceOptions {
    fn default() -> Self {
        Self {
            layer_height: None,
            infill: None,
            walls: None,
            supports: None,
            brim: None,
            bed_type: None,
            arrange: false,
            orient: false,
            project_settings: false,
            plate: 1,
            copies: None,
            placement: None,
            tower: None,
            output: None,
            output_dir: None,
            replace: false,
            calibration: None,
        }
    }
}

/// The form's raw fields (all text; blank means "keep the profile's").
#[derive(Debug, Default, Clone, Deserialize)]
pub struct OptionsForm {
    #[serde(default)]
    pub layer_height: String,
    #[serde(default)]
    pub infill: String,
    #[serde(default)]
    pub walls: String,
    #[serde(default)]
    pub supports: String,
    #[serde(default)]
    pub brim: String,
    #[serde(default)]
    pub brim_width: String,
    #[serde(default)]
    pub bed_type: String,
    #[serde(default)]
    pub arrange: Option<String>,
    #[serde(default)]
    pub orient: Option<String>,
    #[serde(default)]
    pub project_settings: Option<String>,
    #[serde(default)]
    pub plate: String,
    #[serde(default)]
    pub copies: String,
}

impl OptionsForm {
    /// Sets a field by its form name (multipart forms arrive field by field). Unknown names are
    /// ignored, so they can't reach the profile.
    pub fn set(&mut self, name: &str, value: String) {
        match name {
            "layer_height" => self.layer_height = value,
            "infill" => self.infill = value,
            "walls" => self.walls = value,
            "supports" => self.supports = value,
            "brim" => self.brim = value,
            "brim_width" => self.brim_width = value,
            "bed_type" => self.bed_type = value,
            "arrange" => self.arrange = Some(value),
            "orient" => self.orient = Some(value),
            "project_settings" => self.project_settings = Some(value),
            "plate" => self.plate = value,
            "copies" => self.copies = value,
            _ => {}
        }
    }

    /// Validates the fields. `is_3mf` decides whether project settings and plates apply.
    pub fn parse(&self, is_3mf: bool) -> Result<SliceOptions, String> {
        let layer_height = number::<f64>(&self.layer_height, "Layer height")?
            .map(|v| in_range(v, LAYER_HEIGHT, "Layer height", "mm"))
            .transpose()?;
        let infill = number::<u8>(&self.infill, "Infill")?
            .map(|v| {
                if v <= 100 {
                    Ok(v)
                } else {
                    Err("Infill must be 0–100 %.".to_string())
                }
            })
            .transpose()?;
        let walls = number::<u8>(&self.walls, "Walls")?
            .map(|v| {
                if (WALLS.0..=WALLS.1).contains(&v) {
                    Ok(v)
                } else {
                    Err(format!("Walls must be {}–{}.", WALLS.0, WALLS.1))
                }
            })
            .transpose()?;
        let supports = match self.supports.trim() {
            "" => None,
            "off" => Some(Supports::Off),
            "normal" => Some(Supports::Normal),
            "tree" => Some(Supports::Tree),
            _ => return Err("Supports must be off, normal or tree.".into()),
        };
        let brim = match self.brim.trim() {
            "" => None,
            "auto" => Some(Brim::Auto),
            "off" => Some(Brim::Off),
            "width" => {
                let w = number::<f64>(&self.brim_width, "Brim width")?
                    .ok_or_else(|| "Give the brim's width.".to_string())?;
                Some(Brim::Width(in_range(w, BRIM_WIDTH, "Brim width", "mm")?))
            }
            _ => return Err("Brim must be auto, off or a width.".into()),
        };
        let bed_type = match self.bed_type.trim() {
            "" => None,
            raw => Some(
                settings::bed_type(raw)
                    .ok_or_else(|| "Pick one of Orca's build plates.".to_string())?
                    .to_string(),
            ),
        };
        let project_settings = is_3mf && self.project_settings.is_some();
        let plate = if is_3mf {
            number::<u32>(&self.plate, "Plate")?.unwrap_or(1)
        } else {
            1
        };
        if !(1..=PLATES).contains(&plate) {
            return Err(format!("Plate must be 1–{PLATES}."));
        }
        let copies = match number::<u32>(&self.copies, "Copies")? {
            None | Some(1) => None,
            Some(n) if !(1..=MAX_COPIES).contains(&n) => {
                return Err(format!("Copies must be 1–{MAX_COPIES}."));
            }
            Some(_) if is_3mf => {
                return Err("Copies don't apply to a 3MF project; lay them out in the project.".into());
            }
            Some(n) => Some(n),
        };
        Ok(SliceOptions {
            layer_height,
            infill,
            walls,
            supports,
            brim,
            bed_type,
            arrange: self.arrange.is_some(),
            orient: self.orient.is_some(),
            project_settings,
            plate,
            copies,
            placement: None,
            tower: None,
            output: None,
            output_dir: None,
            replace: false,
            calibration: None,
        })
    }
}

fn number<T: std::str::FromStr>(raw: &str, what: &str) -> Result<Option<T>, String> {
    let raw = raw.trim().trim_end_matches('%').trim();
    if raw.is_empty() {
        return Ok(None);
    }
    raw.parse()
        .map(Some)
        .map_err(|_| format!("{what} must be a number."))
}

fn in_range(v: f64, (lo, hi): (f64, f64), what: &str, unit: &str) -> Result<f64, String> {
    if v.is_finite() && (lo..=hi).contains(&v) {
        Ok(v)
    } else {
        Err(format!("{what} must be {lo}–{hi} {unit}."))
    }
}

/// A float as Orca writes it: `0.2`, `0.16`, `5`.
fn decimal(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

/// The first number of an Orca setting (they are often one-per-extruder arrays of strings).
fn setting_f64(p: &Profile, key: &str) -> Option<f64> {
    let v = match p.get(key)? {
        Value::Array(a) => a.first()?,
        v => v,
    };
    match v {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

impl SliceOptions {
    /// Writes the overrides into `process`. The layer height is also checked against the
    /// machine's own limits when it has them.
    pub fn apply(&self, process: &mut Profile, machine: &Profile) -> Result<(), String> {
        let mut set = |k: &str, v: String| {
            process.insert(k.to_string(), Value::String(v));
        };
        if let Some(h) = self.layer_height {
            let lo = setting_f64(machine, "min_layer_height").filter(|v| *v > 0.0);
            let hi = setting_f64(machine, "max_layer_height").filter(|v| *v > 0.0);
            if lo.is_some_and(|lo| h < lo - 1e-9) || hi.is_some_and(|hi| h > hi + 1e-9) {
                return Err(format!(
                    "This printer takes layer heights of {}–{} mm.",
                    lo.map_or("?".into(), decimal),
                    hi.map_or("?".into(), decimal)
                ));
            }
            set("layer_height", decimal(h));
        }
        if let Some(i) = self.infill {
            set("sparse_infill_density", format!("{i}%"));
        }
        if let Some(w) = self.walls {
            set("wall_loops", w.to_string());
        }
        match self.supports {
            None => {}
            Some(Supports::Off) => set("enable_support", "0".into()),
            Some(s) => {
                set("enable_support", "1".into());
                set(
                    "support_type",
                    if s == Supports::Tree {
                        "tree(auto)"
                    } else {
                        "normal(auto)"
                    }
                    .into(),
                );
                set("support_on_build_plate_only", "1".into());
            }
        }
        match self.brim {
            None => {}
            Some(Brim::Auto) => set("brim_type", "auto_brim".into()),
            Some(Brim::Off) => set("brim_type", "no_brim".into()),
            Some(Brim::Width(w)) => {
                set("brim_type", "outer_only".into());
                set("brim_width", decimal(w));
            }
        }
        if let Some(b) = &self.bed_type {
            set("curr_bed_type", b.clone());
        }
        Ok(())
    }

    /// The CLI switches for the worker.
    pub fn worker(&self) -> WorkerOptions {
        WorkerOptions {
            arrange: self.arrange.then_some(true),
            orient: self.orient,
            plate: self.plate,
            project_settings: self.project_settings,
            copies: self.copies.unwrap_or(1),
            placement: self.placement.clone(),
            tower: self.tower.filter(|_| self.placement.is_some()),
        }
    }

    /// Short labels for the job panel: `0.16 mm layers`, `20 % infill`, …
    pub fn summary(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(c) = &self.calibration {
            out.push(c.summary());
        }
        if self.project_settings {
            out.push("project settings".into());
        }
        if let Some(h) = self.layer_height {
            out.push(format!("{} mm layers", decimal(h)));
        }
        if let Some(i) = self.infill {
            out.push(format!("{i} % infill"));
        }
        if let Some(w) = self.walls {
            out.push(format!("{w} walls"));
        }
        match self.supports {
            Some(Supports::Off) => out.push("no supports".into()),
            Some(Supports::Normal) => out.push("supports".into()),
            Some(Supports::Tree) => out.push("tree supports".into()),
            None => {}
        }
        match self.brim {
            Some(Brim::Auto) => out.push("auto brim".into()),
            Some(Brim::Off) => out.push("no brim".into()),
            Some(Brim::Width(w)) => out.push(format!("{} mm brim", decimal(w))),
            None => {}
        }
        if let Some(b) = &self.bed_type {
            out.push(settings::bed_label(b).to_string());
        }
        if self.arrange {
            out.push("arranged".into());
        }
        if self.orient {
            out.push("oriented".into());
        }
        if let Some(n) = self.copies {
            out.push(format!("{n} copies"));
        }
        if let Some(p) = &self.placement {
            out.push(match p.len() {
                1 => "laid out by hand".into(),
                n => format!("laid out by hand ({n} objects)"),
            });
        }
        if self.plate > 1 {
            out.push(format!("plate {}", self.plate));
        }
        out
    }

    /// Uses a layout from the plate editor.
    pub fn lay_out(&mut self, plate: u32, placed: Vec<Placed>, tower: Option<[f64; 2]>) {
        self.plate = plate;
        self.placement = Some(placed);
        self.tower = tower;
        self.arrange = false;
        self.orient = false;
        self.copies = None;
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }

    /// Stored options; anything unreadable falls back to the defaults.
    pub fn from_json(raw: &str) -> Self {
        serde_json::from_str(raw).unwrap_or_default()
    }

    /// The form fields that reproduce these options (to prefill a reslice).
    pub fn to_form(&self) -> OptionsForm {
        OptionsForm {
            layer_height: self.layer_height.map(decimal).unwrap_or_default(),
            infill: self.infill.map(|v| v.to_string()).unwrap_or_default(),
            walls: self.walls.map(|v| v.to_string()).unwrap_or_default(),
            supports: match self.supports {
                Some(Supports::Off) => "off",
                Some(Supports::Normal) => "normal",
                Some(Supports::Tree) => "tree",
                None => "",
            }
            .into(),
            brim: match self.brim {
                Some(Brim::Auto) => "auto",
                Some(Brim::Off) => "off",
                Some(Brim::Width(_)) => "width",
                None => "",
            }
            .into(),
            brim_width: match self.brim {
                Some(Brim::Width(w)) => decimal(w),
                _ => String::new(),
            },
            bed_type: self.bed_type.clone().unwrap_or_default(),
            arrange: self.arrange.then(|| "on".into()),
            orient: self.orient.then(|| "on".into()),
            project_settings: self.project_settings.then(|| "on".into()),
            plate: if self.plate > 1 {
                self.plate.to_string()
            } else {
                String::new()
            },
            copies: self.copies.map(|n| n.to_string()).unwrap_or_default(),
        }
    }
}

/// The G-code's name on the printer: `<model>_<process>_<filament>.gcode`, or the user's
/// choice, reduced to `[A-Za-z0-9._-]` so it's safe in any path and URL.
pub fn output_name(custom: &str, model: &str, process: &str, filament: &str) -> Option<String> {
    let custom = custom.trim().trim_end_matches(".gcode").trim();
    let stem = |s: &str| s.rsplit_once('.').map_or(s, |(a, _)| a).to_string();
    let raw = if custom.is_empty() {
        [stem(model), process.to_string(), filament.to_string()]
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("_")
    } else {
        custom.to_string()
    };
    let mut out = String::new();
    for c in raw.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') {
            c
        } else {
            '_'
        };
        if c == '_' && out.ends_with('_') {
            continue;
        }
        out.push(c);
    }
    let out: String = out
        .trim_matches(|c| c == '_' || c == '.')
        .chars()
        .take(120)
        .collect();
    let out = out.trim_end_matches(['_', '.']);
    (!out.is_empty()).then(|| format!("{out}.gcode"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn form(pairs: &[(&str, &str)]) -> OptionsForm {
        let mut f = OptionsForm::default();
        for (k, v) in pairs {
            f.set(k, v.to_string());
        }
        f
    }

    fn obj(v: Value) -> Profile {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn blank_form_changes_nothing() {
        let o = form(&[]).parse(false).unwrap();
        assert_eq!(o, SliceOptions::default());
        let mut p = obj(json!({"layer_height": "0.2"}));
        o.apply(&mut p, &Profile::new()).unwrap();
        assert_eq!(p, obj(json!({"layer_height": "0.2"})));
        assert!(o.summary().is_empty());
    }

    #[test]
    fn overrides_map_to_orca_keys() {
        let o = form(&[
            ("layer_height", "0.16"),
            ("infill", "35%"),
            ("walls", "4"),
            ("supports", "tree"),
            ("brim", "width"),
            ("brim_width", "6.5"),
            ("arrange", "on"),
            ("orient", "on"),
        ])
        .parse(false)
        .unwrap();
        let mut p = obj(json!({"layer_height": "0.2", "enable_support": "0"}));
        let machine = obj(json!({"min_layer_height": ["0.08"], "max_layer_height": ["0.32"]}));
        o.apply(&mut p, &machine).unwrap();
        assert_eq!(
            p,
            obj(json!({
                "layer_height": "0.16",
                "sparse_infill_density": "35%",
                "wall_loops": "4",
                "enable_support": "1",
                "support_type": "tree(auto)",
                "support_on_build_plate_only": "1",
                "brim_type": "outer_only",
                "brim_width": "6.5",
            }))
        );
        assert_eq!(
            o.summary(),
            [
                "0.16 mm layers",
                "35 % infill",
                "4 walls",
                "tree supports",
                "6.5 mm brim",
                "arranged",
                "oriented"
            ]
        );
        let w = o.worker();
        assert_eq!(
            (w.arrange, w.orient, w.plate, w.project_settings),
            (Some(true), true, 1, false)
        );
        // Round trip through the DB and back into a form.
        let back = SliceOptions::from_json(&o.to_json());
        assert_eq!(back, o);
        assert_eq!(back.to_form().parse(false).unwrap(), o);
    }

    #[test]
    fn supports_off_and_brims() {
        let mut p = Profile::new();
        let o = form(&[("supports", "off"), ("brim", "off")])
            .parse(false)
            .unwrap();
        o.apply(&mut p, &Profile::new()).unwrap();
        assert_eq!(p, obj(json!({"enable_support": "0", "brim_type": "no_brim"})));
        let mut p = Profile::new();
        let o = form(&[("supports", "normal"), ("brim", "auto")])
            .parse(false)
            .unwrap();
        o.apply(&mut p, &Profile::new()).unwrap();
        assert_eq!(p["support_type"], "normal(auto)");
        assert_eq!(p["brim_type"], "auto_brim");
    }

    #[test]
    fn range_checks() {
        for bad in [
            [("layer_height", "0.01")],
            [("layer_height", "abc")],
            [("layer_height", "NaN")],
            [("infill", "101")],
            [("infill", "-5")],
            [("walls", "0")],
            [("walls", "21")],
            [("supports", "everywhere")],
            [("brim", "huge")],
            [("brim", "width")],
        ] {
            assert!(form(&bad).parse(false).is_err(), "{bad:?}");
        }
        assert!(
            form(&[("brim", "width"), ("brim_width", "50")])
                .parse(false)
                .is_err()
        );
        // The machine's own limits.
        let o = form(&[("layer_height", "0.4")]).parse(false).unwrap();
        let machine = obj(json!({"max_layer_height": ["0.32"]}));
        let err = o.apply(&mut Profile::new(), &machine).unwrap_err();
        assert!(err.contains("0.32"), "{err}");
    }

    #[test]
    fn bed_type() {
        let o = form(&[("bed_type", "Textured PEI Plate")]).parse(false).unwrap();
        assert_eq!(o.bed_type.as_deref(), Some("Textured PEI Plate"));
        let mut p = Profile::new();
        o.apply(&mut p, &Profile::new()).unwrap();
        assert_eq!(p, obj(json!({"curr_bed_type": "Textured PEI Plate"})));
        assert_eq!(o.summary(), ["Textured PEI Plate"]);
        assert_eq!(SliceOptions::from_json(&o.to_json()), o);
        assert_eq!(o.to_form().parse(false).unwrap(), o);
        assert!(form(&[("bed_type", "Glass")]).parse(false).is_err());
        assert_eq!(
            SliceOptions::from_json(r#"{"infill": 20}"#).bed_type,
            None,
            "old jobs"
        );
    }

    #[test]
    fn copies() {
        let o = form(&[("copies", "4")]).parse(false).unwrap();
        assert_eq!(o.copies, Some(4));
        assert_eq!(o.worker().copies, 4);
        assert_eq!(o.summary(), ["4 copies"]);
        assert_eq!(SliceOptions::from_json(&o.to_json()), o);
        assert_eq!(o.to_form().parse(false).unwrap(), o);
        // One copy is the default, and isn't stored.
        assert_eq!(form(&[("copies", "1")]).parse(false).unwrap().copies, None);
        assert_eq!(SliceOptions::default().worker().copies, 1);
        for bad in ["0", "51", "two"] {
            assert!(form(&[("copies", bad)]).parse(false).is_err(), "{bad}");
        }
        assert!(form(&[("copies", "2")]).parse(true).is_err(), "not for a 3MF");
        // Old jobs, stored before copies existed, still read.
        assert_eq!(SliceOptions::from_json(r#"{"infill": 20}"#).copies, None);
    }

    #[test]
    fn three_mf_only_options() {
        let f = form(&[("project_settings", "on"), ("plate", "3")]);
        let stl = f.parse(false).unwrap();
        assert!(!stl.project_settings);
        assert_eq!(stl.plate, 1);
        let mf = f.parse(true).unwrap();
        assert!(mf.project_settings);
        assert_eq!(mf.plate, 3);
        assert!(form(&[("plate", "0")]).parse(true).is_err());
        assert!(form(&[("plate", "65")]).parse(true).is_err());
    }

    #[test]
    fn placements() {
        let one = r#"{"item":0,"x":10,"y":20.5,"rot":[1,0,0,0]}"#;
        let p = parse_placement(&format!("[{one},{one}]")).unwrap();
        assert_eq!((p.len(), p[1].y), (2, 20.5));
        for bad in [
            "",
            "[]",
            "{}",
            r#"[{"item":-1,"x":1,"y":1,"rot":[1,0,0,0]}]"#,
            r#"[{"item":0,"x":1,"y":1,"rot":[0,0,0,0]}]"#,
            r#"[{"item":0,"x":1e9,"y":1,"rot":[1,0,0,0]}]"#,
            r#"[{"item":0,"x":1,"y":1,"rot":[1,0,0,0],"z":4}]"#,
            &format!("[{}]", vec![one; MAX_PLACED + 1].join(",")),
        ] {
            assert!(parse_placement(bad).is_err(), "{bad}");
        }
        let mut o = form(&[("arrange", "on"), ("orient", "on"), ("copies", "3")])
            .parse(false)
            .unwrap();
        o.lay_out(1, p, parse_tower("[20.5, -3]").unwrap());
        let w = o.worker();
        assert_eq!(w.tower, Some([20.5, -3.0]));
        assert_eq!((w.arrange, w.orient, w.copies), (None, false, 1));
        assert_eq!(SliceOptions::from_json(&o.to_json()), o);
        assert_eq!(o.summary(), ["laid out by hand (2 objects)"]);
        // Without one the field isn't sent at all.
        let plain = serde_json::to_string(&SliceOptions::default().worker()).unwrap();
        assert!(
            !plain.contains("placement") && !plain.contains("tower"),
            "{plain}"
        );
        assert_eq!(parse_tower(" "), Ok(None));
        for bad in ["[1]", "[1,2,3]", "[1e9,0]", "{}", "null"] {
            assert!(parse_tower(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unknown_fields_go_nowhere() {
        let f = form(&[("machine_start_gcode", "M112"), ("layer_height", "0.2")]);
        let o = f.parse(false).unwrap();
        let mut p = Profile::new();
        o.apply(&mut p, &Profile::new()).unwrap();
        assert_eq!(p.keys().collect::<Vec<_>>(), ["layer_height"]);
        assert!(serde_json::from_str::<SliceOptions>(r#"{"machine_start_gcode": "M112"}"#).is_err());
        assert_eq!(SliceOptions::from_json("not json"), SliceOptions::default());
    }

    #[test]
    fn output_names() {
        assert_eq!(
            output_name(
                "",
                "Benchy v2.STL",
                "0.20mm Standard @Voron",
                "Generic PLA @System"
            )
            .as_deref(),
            Some("Benchy_v2_0.20mm_Standard_Voron_Generic_PLA_System.gcode")
        );
        assert_eq!(
            output_name("  my part.gcode ", "x.stl", "p", "f").as_deref(),
            Some("my_part.gcode")
        );
        assert_eq!(
            output_name("../../etc/passwd", "x.stl", "p", "f").as_deref(),
            Some("etc_passwd.gcode")
        );
        assert_eq!(output_name("___", "", "", ""), None);
        assert!(output_name(&"x".repeat(500), "", "", "").unwrap().len() <= 126);
    }
}
