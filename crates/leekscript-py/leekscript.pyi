"""Python bindings of leekscript-rs, an unofficial LeekScript toolchain.

Every function takes keyword options (the fields of the JSON request of `leekscript-json`) and
returns the JSON response as a dict. `*_json` variants take and return JSON text. Bad requests
raise ValueError; failed operations raise LeekScriptError.
"""

from typing import Any, Mapping, Optional

__version__: str

Json = dict[str, Any]

class LeekScriptError(Exception):
    """A LeekScript operation failed (a file with syntax errors, an AI that does not compile)."""

def parse(
    source: str,
    *,
    name: str = ...,
    files: Mapping[str, str] = ...,
    version: int = 4,
    strict: bool = False,
) -> Json:
    """Parses a program: {ok, version, strict, files, diagnostics} (syntax diagnostics)."""

def check(
    source: str,
    *,
    name: str = ...,
    files: Mapping[str, str] = ...,
    version: int = 4,
    strict: bool = False,
    manifest: Optional[Mapping[str, Any]] = None,
) -> Json:
    """Analyses a program: {ok, version, strict, files, diagnostics}."""

def format(
    source: str,
    *,
    version: int = 4,
    config: Mapping[str, Any] = ...,
) -> Json:
    """Formats a file: {formatted, changed}. Raises LeekScriptError on syntax errors."""

def run(
    source: str,
    *,
    version: int = 4,
    strict: bool = False,
    max_ops: int = ...,
    max_ram: int = ...,
    max_depth: int = 6000,
    seed: int = 0,
    manifest: Optional[Mapping[str, Any]] = None,
) -> Json:
    """Compiles and runs a snippet: {result, ops, ram, error, diagnostics, logs}."""

def parse_json(request: str) -> str:
    """`parse` on JSON text."""

def check_json(request: str) -> str:
    """`check` on JSON text."""

def format_json(request: str) -> str:
    """`format` on JSON text."""

def run_json(request: str) -> str:
    """`run` on JSON text."""

class Ai:
    """A persistent AI without host functions: globals persist between turns."""

    def __init__(
        self,
        source: str,
        *,
        name: str = ...,
        files: Mapping[str, str] = ...,
        version: int = 4,
        strict: bool = False,
        manifest: Optional[Mapping[str, Any]] = None,
        seed: int = 0,
        max_ram: int = ...,
        max_depth: int = 6000,
    ) -> None: ...
    @property
    def diagnostics(self) -> Json:
        """The program's `check` response."""
    def run_turn(self, budget: int) -> Json:
        """Runs one turn: {result, ops, ram, error, logs, trace}."""
    def run_turn_json(self, budget: int) -> str:
        """`run_turn` returning JSON text."""
