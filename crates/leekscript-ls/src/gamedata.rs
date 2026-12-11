//! Leek Wars game data (the site's `data/get-all` response): weapon and chip statistics, what
//! effect, state, area, launch type and summon constants stand for, and item names for
//! numeric ids. Shown in hovers and completion.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// An effect of a weapon or chip.
#[derive(Debug, Clone, PartialEq)]
pub struct Effect {
    /// Effect type (`EFFECT_…` value).
    pub ty: i64,
    /// Base value.
    pub value1: f64,
    /// Random extra (the value is between `value1` and `value1 + value2`).
    pub value2: f64,
    /// Duration in turns (0: immediate).
    pub turns: i64,
    /// Targets (`EFFECT_TARGET_…` bits).
    pub targets: i64,
    /// Modifiers (`EFFECT_MODIFIER_…` bits).
    pub modifiers: i64,
}

/// A weapon or a chip.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    /// Item id (the `WEAPON_…` / `CHIP_…` value).
    pub item: i64,
    /// Name (`pistol`).
    pub name: String,
    /// A chip (else a weapon).
    pub chip: bool,
    /// Level needed.
    pub level: i64,
    /// TP cost.
    pub cost: i64,
    /// Range.
    pub min_range: i64,
    /// Range.
    pub max_range: i64,
    /// Launch pattern (`LAUNCH_TYPE_…`).
    pub launch_type: i64,
    /// Needs a line of sight.
    pub los: bool,
    /// Area (`AREA_…`).
    pub area: i64,
    /// Uses per turn (-1 or 0: no limit).
    pub max_uses: i64,
    /// Chips: cooldown in turns.
    pub cooldown: i64,
    /// Chips: cooldown at the start of the fight.
    pub initial_cooldown: i64,
    /// Chips: the cooldown is shared by the team.
    pub team_cooldown: bool,
    /// Effects.
    pub effects: Vec<Effect>,
    /// Weapons: passive effects.
    pub passive: Vec<Effect>,
}

/// A summon (bulb) template.
#[derive(Debug, Clone, PartialEq)]
pub struct Summon {
    /// Name (`puny_bulb`).
    pub name: String,
    /// Its chips (ids).
    pub chips: Vec<i64>,
    /// Characteristic ranges (name, min, max), at the summoner's lowest and highest level.
    pub characteristics: Vec<(String, i64, i64)>,
}

/// The game data the editor shows.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct GameData {
    /// Constants of the game (name → value).
    pub constants: HashMap<String, i64>,
    /// Weapons and chips by item id.
    pub tools: HashMap<i64, Tool>,
    /// Item names by id.
    pub items: HashMap<i64, String>,
    /// Summon templates by id (`BULB_…` values).
    pub summons: HashMap<i64, Summon>,
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_f64().map(|f| f as i64))
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn effects(v: Option<&Value>) -> Vec<Effect> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|e| Effect {
                    // `id` is the effect type (`EFFECT_…`).
                    ty: e.get("id").and_then(int).unwrap_or(0),
                    value1: e.get("value1").and_then(Value::as_f64).unwrap_or(0.0),
                    value2: e.get("value2").and_then(Value::as_f64).unwrap_or(0.0),
                    turns: e.get("turns").and_then(int).unwrap_or(0),
                    targets: e.get("targets").and_then(int).unwrap_or(0),
                    modifiers: e.get("modifiers").and_then(int).unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The values of an object (`{"1": {…}}`) or array.
fn entries(v: Option<&Value>) -> Vec<&Value> {
    match v {
        Some(Value::Object(m)) => m.values().collect(),
        Some(Value::Array(a)) => a.iter().collect(),
        _ => Vec::new(),
    }
}

impl GameData {
    /// Reads the `data/get-all` response (or its `data` object).
    pub fn parse(json: &Value) -> GameData {
        let d = json.get("data").unwrap_or(json);
        let mut out = GameData::default();
        for c in entries(d.get("constants")) {
            if let (Some(n), Some(v)) = (c.get("name").and_then(Value::as_str), c.get("value"))
                && let Some(v) = int(v)
            {
                let deprecated = c.get("deprecated").and_then(Value::as_bool) == Some(true);
                if !deprecated || !out.constants.contains_key(n) {
                    out.constants.insert(n.to_string(), v);
                }
            }
        }
        for i in entries(d.get("items")) {
            if let (Some(id), Some(n)) = (i.get("id").and_then(int), i.get("name")) {
                out.items
                    .insert(id, n.as_str().unwrap_or_default().to_string());
            }
        }
        let tool = |t: &Value, item: i64, chip: bool| -> Tool {
            let g = |k: &str| t.get(k).and_then(int).unwrap_or(0);
            Tool {
                item,
                name: t
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                chip,
                level: g("level"),
                cost: g("cost"),
                min_range: g("min_range"),
                max_range: g("max_range"),
                launch_type: g("launch_type"),
                los: t.get("los").and_then(Value::as_bool).unwrap_or(false),
                area: g("area"),
                max_uses: g("max_uses"),
                cooldown: g("cooldown"),
                initial_cooldown: g("initial_cooldown"),
                team_cooldown: t
                    .get("team_cooldown")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                effects: effects(t.get("effects")),
                passive: effects(t.get("passive_effects")),
            }
        };
        for w in entries(d.get("weapons")) {
            if let Some(item) = w.get("item").and_then(int) {
                out.tools.insert(item, tool(w, item, false));
            }
        }
        for c in entries(d.get("chips")) {
            if let Some(id) = c.get("id").and_then(int) {
                out.tools.insert(id, tool(c, id, true));
            }
        }
        for s in entries(d.get("summon_templates")) {
            let Some(id) = s.get("id").and_then(int) else {
                continue;
            };
            let mut characteristics: Vec<(String, i64, i64)> = s
                .get("characteristics")
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| {
                            let a = v.as_array()?;
                            Some((k.clone(), int(a.first()?)?, int(a.get(1)?)?))
                        })
                        .collect()
                })
                .unwrap_or_default();
            characteristics.sort();
            out.summons.insert(
                id,
                Summon {
                    name: s
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    chips: entries(s.get("chips"))
                        .into_iter()
                        .filter_map(int)
                        .collect(),
                    characteristics,
                },
            );
        }
        out
    }

    /// Loads a `data/get-all` JSON file.
    pub fn load(path: &Path) -> Result<GameData, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let json: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(GameData::parse(&json))
    }

    /// The default location: `$XDG_DATA_HOME/leekscript/leekwars-data.json` (else under
    /// `~/.local/share`).
    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
        Some(base.join("leekscript/leekwars-data.json"))
    }

    /// The name of the constant of a family (`EFFECT_TARGET_`) with that value.
    fn name_of(&self, prefix: &str, value: i64, exclude: &[&str]) -> Option<&str> {
        let mut names: Vec<&String> = self
            .constants
            .iter()
            .filter(|(n, v)| {
                **v == value && n.starts_with(prefix) && !exclude.iter().any(|x| n.starts_with(x))
            })
            .map(|(n, _)| n)
            .collect();
        names.sort();
        names.first().map(|n| &n[prefix.len()..])
    }

    /// An effect type's name (`damage`).
    fn effect_name(&self, ty: i64) -> String {
        self.name_of("EFFECT_", ty, &["EFFECT_TARGET_", "EFFECT_MODIFIER_"])
            .map_or_else(|| format!("effect {ty}"), words)
    }

    /// The names of the set bits of a flag family.
    fn flags(&self, prefix: &str, bits: i64) -> Vec<String> {
        let mut out: Vec<(i64, String)> = self
            .constants
            .iter()
            .filter(|(n, v)| n.starts_with(prefix) && **v > 0 && bits & **v == **v)
            .map(|(n, v)| (*v, words(&n[prefix.len()..])))
            .collect();
        out.sort();
        out.into_iter().map(|(_, n)| n).collect()
    }

    /// An effect, one line.
    fn effect_line(&self, e: &Effect) -> String {
        let mut s = self.effect_name(e.ty);
        let num = |x: f64| {
            if x.fract() == 0.0 {
                format!("{x:.0}")
            } else {
                format!("{x}")
            }
        };
        let add_state = self.constants.get("EFFECT_ADD_STATE") == Some(&e.ty);
        if add_state && let Some(n) = self.name_of("STATE_", e.value1 as i64, &[]) {
            s.push_str(&format!(" {}", words(n)));
        } else if e.value1 != 0.0 || e.value2 != 0.0 {
            if e.value2 != 0.0 {
                s.push_str(&format!(
                    " {} to {}",
                    num(e.value1),
                    num(e.value1 + e.value2)
                ));
            } else {
                s.push_str(&format!(" {}", num(e.value1)));
            }
        }
        if e.turns > 0 {
            s.push_str(&format!(
                ", {} turn{}",
                e.turns,
                if e.turns > 1 { "s" } else { "" }
            ));
        }
        let all = self
            .constants
            .iter()
            .filter(|(n, _)| n.starts_with("EFFECT_TARGET_") && *n != "EFFECT_TARGET_ALWAYS_CASTER")
            .fold(0, |a, (_, v)| a | v);
        if e.targets != all {
            let t = self.flags("EFFECT_TARGET_", e.targets);
            if !t.is_empty() {
                s.push_str(&format!(" — targets: {}", t.join(", ")));
            }
        }
        let m = self.flags("EFFECT_MODIFIER_", e.modifiers);
        if !m.is_empty() {
            s.push_str(&format!(" ({})", m.join(", ")));
        }
        s
    }

    /// A weapon's or chip's statistics (Markdown).
    pub fn tool_doc(&self, t: &Tool) -> String {
        let mut lines = vec![format!(
            "**{}** · {} · level {}",
            words(&t.name),
            if t.chip { "chip" } else { "weapon" },
            t.level
        )];
        let range = if t.min_range == t.max_range {
            format!("range {}", t.max_range)
        } else {
            format!("range {}–{}", t.min_range, t.max_range)
        };
        let mut l = format!("{} TP · {range}", t.cost);
        if let Some(n) = self.name_of("LAUNCH_TYPE_", t.launch_type, &[]) {
            l.push_str(&format!(" ({})", words(n)));
        }
        l.push_str(if t.los {
            " · line of sight"
        } else {
            " · no line of sight"
        });
        if let Some(a) = self.name_of("AREA_", t.area, &[]) {
            l.push_str(&format!(" · area: {}", words(a)));
        }
        lines.push(l);
        let mut l = Vec::new();
        if t.max_uses > 0 {
            l.push(format!(
                "{} use{} per turn",
                t.max_uses,
                if t.max_uses > 1 { "s" } else { "" }
            ));
        }
        if t.cooldown > 0 {
            l.push(format!(
                "cooldown {}{}",
                t.cooldown,
                if t.team_cooldown { " (team)" } else { "" }
            ));
        }
        if t.initial_cooldown > 0 {
            l.push(format!("initial cooldown {}", t.initial_cooldown));
        }
        if !l.is_empty() {
            lines.push(l.join(" · "));
        }
        let mut out = lines.join("  \n");
        if !t.effects.is_empty() {
            out.push_str("\n\nEffects:\n");
            for e in &t.effects {
                out.push_str(&format!("- {}\n", self.effect_line(e)));
            }
        }
        if !t.passive.is_empty() {
            out.push_str("\nPassive effects:\n");
            for e in &t.passive {
                out.push_str(&format!("- {}\n", self.effect_line(e)));
            }
        }
        out.trim_end().to_string()
    }

    /// A short line for completion details (`3 TP · range 1–7`).
    pub fn tool_detail(&self, t: &Tool) -> String {
        format!(
            "{} TP · range {}–{} · level {}",
            t.cost, t.min_range, t.max_range, t.level
        )
    }

    /// The weapon or chip of a `WEAPON_…` / `CHIP_…` constant.
    pub fn tool_of_constant(&self, name: &str) -> Option<&Tool> {
        if !name.starts_with("WEAPON_") && !name.starts_with("CHIP_") {
            return None;
        }
        let t = self.tools.get(self.constants.get(name)?)?;
        (t.chip == name.starts_with("CHIP_")).then_some(t)
    }

    /// Names of the weapons and chips matching a predicate, sorted, at most `max` (and how many
    /// more).
    fn tools_where(&self, f: impl Fn(&Tool) -> bool, max: usize) -> Option<String> {
        let mut names: Vec<String> = self
            .tools
            .values()
            .filter(|t| f(t))
            .map(|t| {
                format!(
                    "{} {}",
                    if t.chip { "chip" } else { "weapon" },
                    words(&t.name)
                )
            })
            .collect();
        if names.is_empty() {
            return None;
        }
        names.sort();
        let more = names.len().saturating_sub(max);
        names.truncate(max);
        let mut s = names.join(", ");
        if more > 0 {
            s.push_str(&format!(" and {more} more"));
        }
        Some(s)
    }

    /// What a game constant stands for (Markdown), when known.
    pub fn constant_doc(&self, name: &str) -> Option<String> {
        if let Some(t) = self.tool_of_constant(name) {
            return Some(self.tool_doc(t));
        }
        let v = *self.constants.get(name)?;
        let used = |what: &str, f: &dyn Fn(&Tool) -> bool| {
            self.tools_where(f, 8).map(|s| format!("{what}: {s}."))
        };
        let family = |p: &str| name.strip_prefix(p);
        if let Some(n) = family("EFFECT_TARGET_") {
            return Some(format!(
                "Effect target flag: the effect applies to {}.",
                words(n)
            ));
        }
        if let Some(n) = family("EFFECT_MODIFIER_") {
            return Some(format!("Effect modifier flag: {}.", words(n)));
        }
        if let Some(n) = family("EFFECT_") {
            let mut s = format!("Effect type: {}.", words(n));
            if let Some(u) = used("Used by", &|t| {
                t.effects.iter().chain(&t.passive).any(|e| e.ty == v)
            }) {
                s.push_str(&format!("\n\n{u}"));
            }
            return Some(s);
        }
        if let Some(n) = family("STATE_") {
            let mut s = format!("Entity state: {}.", words(n));
            let add = self.constants.get("EFFECT_ADD_STATE").copied();
            if let Some(u) = used("Added by", &|t| {
                t.effects
                    .iter()
                    .chain(&t.passive)
                    .any(|e| Some(e.ty) == add && e.value1 as i64 == v)
            }) {
                s.push_str(&format!("\n\n{u}"));
            }
            return Some(s);
        }
        if let Some(n) = family("ENTITY_") {
            return Some(format!("Entity type: {}.", words(n)));
        }
        if let Some(n) = family("MOB_") {
            return Some(format!("Mob type: {}.", words(n)));
        }
        if family("BULB_").is_some() {
            let s = self.summons.get(&v)?;
            let mut out = format!("Summon: **{}**", words(&s.name));
            let chips: Vec<String> = s
                .chips
                .iter()
                .map(|c| self.tools.get(c).map_or(c.to_string(), |t| words(&t.name)))
                .collect();
            if !chips.is_empty() {
                out.push_str(&format!("  \nChips: {}", chips.join(", ")));
            }
            let stats: Vec<String> = s
                .characteristics
                .iter()
                .filter(|(_, a, b)| *a != 0 || *b != 0)
                .map(|(k, a, b)| format!("{k} {a}–{b}"))
                .collect();
            if !stats.is_empty() {
                out.push_str(&format!("  \nCharacteristics: {}", stats.join(", ")));
            }
            return Some(out);
        }
        if let Some(n) = family("AREA_") {
            let mut s = format!("Area of effect: {}.", words(n));
            if let Some(u) = used("Used by", &|t| t.area == v) {
                s.push_str(&format!("\n\n{u}"));
            }
            return Some(s);
        }
        if let Some(n) = family("LAUNCH_TYPE_") {
            let mut s = format!("Launch pattern: {}.", words(n));
            if let Some(u) = used("Used by", &|t| t.launch_type == v) {
                s.push_str(&format!("\n\n{u}"));
            }
            return Some(s);
        }
        None
    }

    /// The item an id stands for (Markdown), as the argument of a parameter named `param`
    /// (`weapon`, `chip`, `item`…).
    pub fn id_doc(&self, param: &str, id: i64) -> Option<String> {
        let p = param.to_ascii_lowercase();
        let tool = self.tools.get(&id);
        if p.contains("weapon") || p.contains("chip") {
            let t = tool.filter(|t| t.chip == p.contains("chip"))?;
            let constant = format!(
                "{}_{}",
                if t.chip { "CHIP" } else { "WEAPON" },
                t.name.to_ascii_uppercase()
            );
            let mut s = self.tool_doc(t);
            if self.constants.get(&constant) == Some(&id) {
                s.push_str(&format!("\n\nConstant: `{constant}`"));
            }
            return Some(s);
        }
        if p.contains("item") {
            return match tool {
                Some(t) => Some(self.tool_doc(t)),
                None => self
                    .items
                    .get(&id)
                    .map(|n| format!("Item {id}: **{}**", words(n))),
            };
        }
        None
    }
}

/// `CIRCLE_1` / `puny_bulb` as words: `circle 1`, `puny bulb`.
fn words(s: &str) -> String {
    s.replace('_', " ").to_lowercase()
}
