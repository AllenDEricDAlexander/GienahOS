#!/usr/bin/env python3
"""End-to-end native KiCad 10.0.8 verification & manufacturing/3D export suite for YB-BST01."""
from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import Dict, List, Tuple

TOOLS_DIR = Path(__file__).resolve().parent
KICAD_DIR = TOOLS_DIR.parent
sys.path.insert(0, str(TOOLS_DIR))

from yb_bst01_data import COMPONENTS, MOUNTING_HOLES  # noqa: E402

KICAD_CLI = "/opt/homebrew/bin/kicad-cli"


def run_cmd(label: str, args: List[str]) -> Tuple[int, str, str]:
    cmd = [KICAD_CLI] + args
    res = subprocess.run(cmd, cwd=KICAD_DIR, capture_output=True, text=True, timeout=180)
    print(f"[verify] {label}: exit={res.returncode} ({' '.join(cmd)})")
    if res.returncode != 0:
        print("STDOUT:", res.stdout)
        print("STDERR:", res.stderr)
        raise SystemExit(f"Verification step '{label}' failed with exit code {res.returncode}")
    return res.returncode, res.stdout.strip(), res.stderr.strip()


def verify_netlist_parity() -> int:
    with tempfile.NamedTemporaryFile(suffix=".xml", delete=False) as tf:
        xml_path = Path(tf.name)
    try:
        run_cmd("export-netlist-xml", ["sch", "export", "netlist", "--format", "kicadxml", "-o", str(xml_path), "yb-bst01.kicad_sch"])
        root = ET.parse(xml_path).getroot()
        comp_refs = {c.get("ref") for c in root.findall("./components/comp")}
        expected_refs = {c.ref for c in COMPONENTS}
        assert comp_refs == expected_refs, (
            f"Schematic RefDes set mismatch: missing={expected_refs - comp_refs}, extra={comp_refs - expected_refs}"
        )

        actual_pin_nets: Dict[Tuple[str, str], str] = {}
        for net in root.findall("./nets/net"):
            nname = net.get("name", "")
            for node in net.findall("node"):
                actual_pin_nets[(node.get("ref", ""), node.get("pin", ""))] = nname

        checked = 0
        for comp in COMPONENTS:
            for pnum, expected_net in comp.pins.items():
                got = actual_pin_nets.get((comp.ref, pnum), "")
                if expected_net == "NC":
                    assert got == "" or got.startswith("unconnected-"), (
                        f"Expected NC on {comp.ref}.{pnum}, got '{got}'"
                    )
                else:
                    # Single-sheet local labels export as `/<label>` or `<label>` in kicadxml
                    norm_got = got.lstrip("/")
                    assert norm_got == expected_net, (
                        f"Pin net mismatch on {comp.ref}.{pnum}: expected '{expected_net}', got '{got}'"
                    )
                checked += 1
        print(f"[verify] Netlist parity PASS: {len(comp_refs)} RefDes, {checked} pin assignments verified.")
        return checked
    finally:
        xml_path.unlink(missing_ok=True)


def main() -> int:
    _, ver_out, _ = run_cmd("version", ["version"])
    assert ver_out.startswith("10.0"), f"Expected stable KiCad 10.0.x CLI, got {ver_out}"

    # Format check: ensure files are stable KiCad 10.0 (not 10.99 nightly)
    for fname in ("yb-bst01.kicad_sch", "yb-bst01.kicad_pcb", "yb-bst01.kicad_sym"):
        txt = (KICAD_DIR / fname).read_text()
        assert '"10.99"' not in txt, f"Found 10.99 nightly marker in {fname}"
    pcb_txt = (KICAD_DIR / "yb-bst01.kicad_pcb").read_text()
    assert "(filled_polygon" in pcb_txt, "Missing (filled_polygon ...) blocks in yb-bst01.kicad_pcb"

    # 1. Native ERC (--severity-all --exit-code-violations)
    run_cmd(
        "erc-json",
        ["sch", "erc", "--format", "json", "--severity-all", "--exit-code-violations", "-o", "/tmp/yb-bst01-erc.json", "yb-bst01.kicad_sch"],
    )
    erc_data = json.loads(Path("/tmp/yb-bst01-erc.json").read_text())
    erc_viols = [v for s in erc_data["sheets"] for v in s["violations"]]
    assert len(erc_viols) == 0, f"Expected 0 ERC violations, got {len(erc_viols)}"

    # 2. Native DRC + Schematic Parity (--schematic-parity --severity-all --exit-code-violations)
    run_cmd(
        "drc-json",
        ["pcb", "drc", "--format", "json", "--schematic-parity", "--severity-all", "--exit-code-violations", "-o", "/tmp/yb-bst01-drc.json", "yb-bst01.kicad_pcb"],
    )
    drc_data = json.loads(Path("/tmp/yb-bst01-drc.json").read_text())
    assert len(drc_data["violations"]) == 0, f"DRC violations: {drc_data['violations']}"
    assert len(drc_data["unconnected_items"]) == 0, f"Unconnected items: {drc_data['unconnected_items']}"
    assert len(drc_data["schematic_parity"]) == 0, f"Schematic parity errors: {drc_data['schematic_parity']}"

    # 3. Pin-by-pin netlist verification
    checked_pins = verify_netlist_parity()

    # 4. Mandatory fabrication, BOM, PDF, STEP, and 3D render exports
    for sub in ("bom", "fab/gerbers", "STEP", "renders"):
        (KICAD_DIR / sub).mkdir(parents=True, exist_ok=True)

    run_cmd("export-sch-pdf", ["sch", "export", "pdf", "-o", "bom/yb-bst01-schematic.pdf", "yb-bst01.kicad_sch"])
    run_cmd(
        "export-bom-csv",
        [
            "sch", "export", "bom",
            "--fields", "Reference,Value,Footprint,${QUANTITY},MPN,Manufacturer,LCSC,Datasheet,Description",
            "--labels", "Reference,Value,Footprint,Qty,MPN,Manufacturer,LCSC,Datasheet,Description",
            "--group-by", "Value,Footprint,MPN",
            "-o", "bom/yb-bst01-bom.csv",
            "yb-bst01.kicad_sch",
        ],
    )
    run_cmd("export-gerbers", ["pcb", "export", "gerbers", "-o", "fab/gerbers/", "yb-bst01.kicad_pcb"])
    run_cmd("export-drill", ["pcb", "export", "drill", "-o", "fab/gerbers/", "yb-bst01.kicad_pcb"])
    run_cmd("export-pos", ["pcb", "export", "pos", "--format", "csv", "-o", "fab/yb-bst01-pos.csv", "yb-bst01.kicad_pcb"])
    run_cmd("export-step", ["pcb", "export", "step", "--subst-models", "--force", "-o", "STEP/yb-bst01-pcba.step", "yb-bst01.kicad_pcb"])
    run_cmd("render-top", ["pcb", "render", "--side", "top", "--width", "1920", "--height", "1440", "-o", "renders/pcb_top.png", "yb-bst01.kicad_pcb"])
    run_cmd("render-bottom", ["pcb", "render", "--side", "bottom", "--width", "1920", "--height", "1440", "-o", "renders/pcb_bottom.png", "yb-bst01.kicad_pcb"])
    run_cmd("render-iso", ["pcb", "render", "--side", "top", "--rotate", "-35,0,35", "--width", "1920", "--height", "1440", "-o", "renders/pcb_iso.png", "yb-bst01.kicad_pcb"])

    required_outputs = [
        "bom/yb-bst01-schematic.pdf",
        "bom/yb-bst01-bom.csv",
        "fab/yb-bst01-pos.csv",
        "STEP/yb-bst01-pcba.step",
        "renders/pcb_top.png",
        "renders/pcb_bottom.png",
        "renders/pcb_iso.png",
    ]
    for rel in required_outputs:
        p = KICAD_DIR / rel
        assert p.exists() and p.stat().st_size > 0, f"Export missing or empty: {p}"
    gerber_files = list((KICAD_DIR / "fab/gerbers").glob("*"))
    assert len(gerber_files) >= 9, f"Expected >= 9 Gerber/Drill files, got {len(gerber_files)}"

    summary = {
        "kicad_cli_version": ver_out,
        "electrical_components": len(COMPONENTS),
        "mounting_holes": len(MOUNTING_HOLES),
        "checked_pins": checked_pins,
        "erc_violations": 0,
        "drc_violations": 0,
        "unconnected_items": 0,
        "schematic_parity_violations": 0,
        "gerber_and_drill_files": len(gerber_files),
        "step_size_bytes": (KICAD_DIR / "STEP/yb-bst01-pcba.step").stat().st_size,
    }
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
