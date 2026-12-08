//! Manifest tests: types, serde, validation, hash, lookups.

use leekscript_host::{
    ConstValue, FnId, FunctionLookup, HostConstant, HostFunction, HostManifest, HostType,
    ManifestError, ManifestHash,
};

fn sample() -> HostManifest {
    let mut m = HostManifest::new("sample", "1");
    m.functions.push(
        HostFunction::new(FnId(1), "getLife", HostType::Int)
            .param("entity", HostType::Int.nullable())
            .optional_from(0)
            .cost(15),
    );
    m.functions.push(
        HostFunction::new(FnId(2), "color", HostType::Int)
            .param("r", HostType::Int)
            .versions(1, Some(3))
            .replaced_by("getColor"),
    );
    m.functions
        .push(HostFunction::new(FnId(3), "later", HostType::Void).versions(5, None));
    m.constants
        .push(HostConstant::new("CELL_COUNT", ConstValue::Int(613)));
    m.constants
        .push(HostConstant::new("RATIO", ConstValue::Real(0.5)));
    m.constants.push(HostConstant::new(
        "NAME",
        ConstValue::String("x".to_string()),
    ));
    m
}

#[test]
fn type_strings_round_trip() {
    for s in [
        "any",
        "integer",
        "integer | null",
        "Array<integer>",
        "Map<string, Array<real | null>>",
        "function",
        "number",
    ] {
        let t: HostType = s.parse().unwrap();
        assert_eq!(t.to_string(), s);
    }
    assert_eq!(
        "Array".parse::<HostType>().unwrap(),
        HostType::array(HostType::Any)
    );
    assert!("Array<".parse::<HostType>().is_err());
    assert!("integer |".parse::<HostType>().is_err());
    assert!("whatever".parse::<HostType>().is_err());
}

#[test]
fn serde_round_trip() {
    let m = sample();
    let json = serde_json::to_string_pretty(&m).unwrap();
    assert!(json.contains("\"return\": \"integer\""));
    assert!(json.contains("\"type\": \"integer | null\""));
    let back: HostManifest = serde_json::from_str(&json).unwrap();
    assert_eq!(back, m);
    assert_eq!(back.hash(), m.hash());
    // Defaults: cost 0, since 1, all parameters required.
    let f: HostFunction = serde_json::from_str(
        r#"{"id": 9, "name": "f", "params": [{"name": "a", "type": "integer"}]}"#,
    )
    .unwrap();
    assert_eq!(
        (f.cost, f.since, f.until, f.min(), f.max()),
        (0, 1, None, 1, 1)
    );
    assert_eq!(f.ret, HostType::Any);
    // Constants: integers stay integers.
    let c: HostConstant = serde_json::from_str(r#"{"name": "A", "value": 3}"#).unwrap();
    assert_eq!(c.value, ConstValue::Int(3));
    let c: HostConstant = serde_json::from_str(r#"{"name": "A", "value": 3.5}"#).unwrap();
    assert_eq!(c.value, ConstValue::Real(3.5));
}

#[test]
fn hash_is_stable_and_order_independent() {
    let m = sample();
    let h = m.hash();
    let mut r = m.clone();
    r.functions.reverse();
    r.constants.reverse();
    r.name = "renamed".into();
    assert_eq!(r.hash(), h);
    let mut c = m.clone();
    c.functions[0].cost = 16;
    assert_ne!(c.hash(), h);
    let mut c = m.clone();
    c.constants[1].value = ConstValue::Real(0.25);
    assert_ne!(c.hash(), h);
    let s = h.to_string();
    assert_eq!(s.len(), 32);
    assert_eq!(s.parse::<ManifestHash>().unwrap(), h);
    // Pinned: the encoding must not change silently.
    assert_eq!(h.to_string(), "7f069e962e156cfdbf11b201e8f52719");
    let json = serde_json::to_string(&h).unwrap();
    assert_eq!(serde_json::from_str::<ManifestHash>(&json).unwrap(), h);
}

#[test]
fn validation() {
    assert_eq!(sample().validate(), Ok(()));
    let mut m = sample();
    m.functions
        .push(HostFunction::new(FnId(1), "other", HostType::Any));
    assert_eq!(m.validate(), Err(ManifestError::DuplicateId(FnId(1))));
    let mut m = sample();
    m.functions
        .push(HostFunction::new(FnId(7), "color", HostType::Any).versions(3, None));
    assert_eq!(m.validate(), Err(ManifestError::Overlap("color".into())));
    let mut m = sample();
    m.functions
        .push(HostFunction::new(FnId(7), "color", HostType::Any).versions(4, None));
    assert_eq!(m.validate(), Ok(()));
    let mut m = sample();
    m.constants
        .push(HostConstant::new("getLife", ConstValue::Int(0)));
    assert!(matches!(m.validate(), Err(ManifestError::Overlap(_))));
    let mut m = sample();
    m.functions
        .push(HostFunction::new(FnId(8), "bad", HostType::Any).versions(4, Some(2)));
    assert!(matches!(m.validate(), Err(ManifestError::BadVersions(_))));
    let mut m = sample();
    m.functions
        .push(HostFunction::new(FnId(8), "bad", HostType::Any).optional_from(2));
    assert!(matches!(m.validate(), Err(ManifestError::BadArity(_))));
}

#[test]
fn lookups() {
    let m = sample();
    let ix = m.index();
    assert!(matches!(ix.function("getLife", 4), FunctionLookup::Found(f) if f.id == FnId(1)));
    assert!(matches!(ix.function("color", 2), FunctionLookup::Found(_)));
    assert_eq!(
        ix.function("color", 4),
        FunctionLookup::Removed {
            until: 3,
            replacement: Some("getColor")
        }
    );
    assert_eq!(
        ix.function("later", 4),
        FunctionLookup::NotAvailable { since: 5 }
    );
    assert_eq!(ix.function("nope", 4), FunctionLookup::Unknown);
    assert!(ix.has_function("later"));
    assert_eq!(
        ix.constant("CELL_COUNT", 1).map(|c| &c.value),
        Some(&ConstValue::Int(613))
    );
    assert!(ix.constant("nope", 1).is_none());
    assert_eq!(m.function(FnId(2)).map(|f| f.name.as_str()), Some("color"));
}
