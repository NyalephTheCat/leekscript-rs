//! Game data in hovers and completion: weapon and chip statistics, what constants stand for,
//! item names for numeric ids.

mod common;

use common::{Session, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

const MANIFEST: &str = r#"{"name": "test", "version": "1",
  "functions": [{"id": 1, "name": "setWeapon", "params": [{"name": "weapon", "type": "integer"}],
                 "return": "boolean", "cost": 1},
                {"id": 2, "name": "useChip", "params": [{"name": "chip", "type": "integer"},
                 {"name": "entity", "type": "integer"}], "return": "integer", "cost": 1}],
  "constants": [{"name": "WEAPON_PISTOL", "value": 37}, {"name": "CHIP_SHOCK", "value": 1},
                {"name": "EFFECT_DAMAGE", "value": 1}, {"name": "AREA_POINT", "value": 1},
                {"name": "BULB_PUNY", "value": 1}, {"name": "STATE_ROOTED", "value": 9}]}"#;

fn data() -> serde_json::Value {
    let effect = |v1: u32, v2: u32| json!([{ "id": 1, "type": 6, "value1": v1, "value2": v2, "turns": 0, "targets": 31, "modifiers": 0 }]);
    json!({ "data": {
        "constants": [
            { "name": "WEAPON_PISTOL", "value": "37" }, { "name": "CHIP_SHOCK", "value": "1" },
            { "name": "EFFECT_DAMAGE", "value": "1" }, { "name": "AREA_POINT", "value": "1" },
            { "name": "LAUNCH_TYPE_CIRCLE", "value": "7" }, { "name": "BULB_PUNY", "value": "1" },
            { "name": "STATE_ROOTED", "value": "9" }, { "name": "EFFECT_ADD_STATE", "value": "59" },
            { "name": "EFFECT_TARGET_ENEMIES", "value": "1" }, { "name": "EFFECT_TARGET_ALLIES", "value": "2" },
            { "name": "EFFECT_TARGET_CASTER", "value": "4" }, { "name": "EFFECT_TARGET_NON_SUMMONS", "value": "8" },
            { "name": "EFFECT_TARGET_SUMMONS", "value": "16" }
        ],
        "items": { "37": { "id": 37, "name": "weapon_pistol" }, "1": { "id": 1, "name": "chip_shock" } },
        "weapons": { "1": { "id": 1, "item": 37, "name": "pistol", "level": 1, "cost": 3,
            "min_range": 1, "max_range": 7, "launch_type": 7, "los": true, "area": 1,
            "max_uses": 4, "effects": effect(15, 5), "passive_effects": [] } },
        "chips": { "1": { "id": 1, "name": "shock", "level": 2, "cost": 2, "min_range": 0,
            "max_range": 6, "launch_type": 7, "los": true, "area": 1, "max_uses": 5,
            "cooldown": 0, "effects": effect(7, 2) },
            "2": { "id": 2, "name": "root", "level": 9, "cost": 4, "min_range": 0, "max_range": 5,
            "launch_type": 7, "los": true, "area": 1, "max_uses": 1, "cooldown": 3,
            "effects": [{ "id": 59, "value1": 9, "value2": 0, "turns": 2, "targets": 1, "modifiers": 0 }] } },
        "summon_templates": { "1": { "id": 1, "name": "puny_bulb", "chips": [1],
            "characteristics": { "life": [50, 300], "magic": [0, 0] } } }
    }})
}

const MAIN: &str = "setWeapon(WEAPON_PISTOL)\nuseChip(1, 0)\nvar e = EFFECT_DAMAGE\nvar b = BULB_PUNY\nvar s = STATE_ROOTED\nvar n = 37\n";

#[test]
fn game_data_in_hover_and_completion() {
    let mut s = Session::start(
        "gamedata",
        &[
            ("main.ls", MAIN),
            (".leekscript/manifest.json", MANIFEST),
            ("data.json", &data().to_string()),
        ],
        json!({ "version": 4, "gameDataPath": "data.json" }),
    );
    let h = s.hover("main.ls", pos(MAIN, "WEAPON_PISTOL", 0, 2));
    assert!(h.contains("**pistol** · weapon · level 1"), "{h}");
    assert!(
        h.contains("3 TP · range 1–7 (circle) · line of sight · area: point"),
        "{h}"
    );
    assert!(h.contains("4 uses per turn"), "{h}");
    assert!(h.contains("- damage 15 to 20"), "{h}");
    // An id given to a `chip` parameter.
    let h = s.hover("main.ls", pos(MAIN, "1, 0", 0, 0));
    assert!(
        h.contains("**shock** · chip") && h.contains("`CHIP_SHOCK`"),
        "{h}"
    );
    // Not an item parameter.
    assert!(s.hover("main.ls", pos(MAIN, "0)", 0, 0)).is_empty());
    assert!(s.hover("main.ls", pos(MAIN, "37", 0, 0)).is_empty());
    let h = s.hover("main.ls", pos(MAIN, "EFFECT_DAMAGE", 0, 2));
    assert!(
        h.contains("Effect type: damage.") && h.contains("chip shock, weapon pistol"),
        "{h}"
    );
    let h = s.hover("main.ls", pos(MAIN, "BULB_PUNY", 0, 2));
    assert!(
        h.contains("**puny bulb**") && h.contains("Chips: shock") && h.contains("life 50–300"),
        "{h}"
    );
    assert!(!h.contains("magic"), "{h}");
    let h = s.hover("main.ls", pos(MAIN, "STATE_ROOTED", 0, 2));
    assert!(
        h.contains("Entity state: rooted.") && h.contains("Added by: chip root."),
        "{h}"
    );

    let r = s.request::<req::Completion>(CompletionParams {
        text_document_position: tdp(&s.uri("main.ls"), pos(MAIN, "EFFECT_DAMAGE", 0, 3)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: None,
    });
    let items: Vec<CompletionItem> = match serde_json::from_value(r).unwrap() {
        CompletionResponse::Array(a) => a,
        CompletionResponse::List(l) => l.items,
    };
    let pistol = items.iter().find(|i| i.label == "WEAPON_PISTOL").unwrap();
    assert_eq!(
        pistol.detail.as_deref(),
        Some("37 · 3 TP · range 1–7 · level 1")
    );
    assert!(pistol.documentation.is_some());
    s.shutdown();
}
