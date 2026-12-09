"""The Python bindings against the golden responses of leekscript-json (the Rust JSON layer).

    maturin develop -m crates/leekscript-py/Cargo.toml
    pytest crates/leekscript-py/tests
"""

import json
import pathlib

import pytest

import leekscript

GOLDEN = pathlib.Path(__file__).resolve().parents[2] / "leekscript-json" / "tests" / "golden"
CASES = json.loads((GOLDEN / "cases.json").read_text(encoding="utf-8"))
EXPECTED = json.loads((GOLDEN / "expected.json").read_text(encoding="utf-8"))


def options(request):
    request = dict(request)
    return request.pop("source", ""), request


@pytest.mark.parametrize("case", CASES, ids=[c["name"] for c in CASES])
def test_dict_api(case):
    want = EXPECTED[case["name"]]
    source, opts = options(case["request"])
    if case["method"] == "ai":
        if not want["ok"]["check"]["ok"]:
            with pytest.raises(leekscript.LeekScriptError) as e:
                leekscript.Ai(source, **opts)
            assert e.value.args[1] == want["ok"]["check"]
            return
        ai = leekscript.Ai(source, **opts)
        got = {"check": ai.diagnostics, "turns": [ai.run_turn(b) for b in case["turns"]]}
        assert got == want["ok"]
        return
    f = getattr(leekscript, case["method"])
    if "error" in want:
        error = ValueError if want["error"]["kind"] == "bad_request" else leekscript.LeekScriptError
        with pytest.raises(error) as e:
            f(source, **opts)
        # serde's position suffix depends on the key order of the request text.
        assert str(e.value).split(" at line")[0] == want["error"]["message"].split(" at line")[0]
    else:
        assert f(source, **opts) == want["ok"]


@pytest.mark.parametrize("case", [c for c in CASES if c["method"] != "ai"], ids=lambda c: c["name"])
def test_json_api(case):
    want = EXPECTED[case["name"]]
    f = getattr(leekscript, case["method"] + "_json")
    if "error" in want:
        with pytest.raises(Exception):
            f(json.dumps(case["request"]))
    else:
        assert json.loads(f(json.dumps(case["request"]))) == want["ok"]


def test_ai_json_turns():
    ai = leekscript.Ai("global n = 0\nn++\nreturn n")
    assert [json.loads(ai.run_turn_json(1000))["result"] for _ in range(3)] == ["1", "2", "3"]


def test_version():
    assert isinstance(leekscript.__version__, str)
