"""Offline export: install torch, transformers, safetensors and onnx==1.24.0 separately, then pass SNAPSHOT OUTPUT."""

import argparse
import hashlib
import json
from importlib import import_module
from pathlib import Path

torch = import_module("torch")
AutoModelForCTC = import_module("transformers").AutoModelForCTC

MODEL = "prj-beatrice/japanese-hubert-base-phoneme-ctc-v4"
REVISION = "f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99"
INPUTS = {
    "config.json": "3c3e7d96cf3cb38dc9c83193157569a150bf1592b9a1364d5f2b2e0f6cb49688",
    "model.safetensors": "6707669b3b73e5471b7e879d33105f8c1821ccb8ba27048f539bf4d0c2a95d93",
    "preprocessor_config.json": "3698647300e38b0a83ccf0ee9b24834e2d262157410305d54a3a1f655ead3002",
    "vocab.json": "9c5c09049b351bf19479c84c646c69dd3f6fa12c2030b4318215ba4458211b05",
}


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


class Export(torch.nn.Module):
    def __init__(self, source: Path) -> None:
        super().__init__()
        self.model = AutoModelForCTC.from_pretrained(
            source, local_files_only=True, attn_implementation="eager"
        ).float()

    def forward(self, samples):
        return self.model(samples).logits


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("snapshot", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root, out = args.snapshot, args.output.resolve()
    if out.is_relative_to(Path(__file__).resolve().parents[1]):
        parser.error("choose an output directory outside the checkout")
    if {name: digest(root / name) for name in INPUTS} != INPUTS:
        parser.error(f"expected {MODEL}@{REVISION}")
    out.mkdir(parents=True, exist_ok=True)
    target = out / "model.onnx"
    torch.manual_seed(0)
    torch.set_num_threads(1)
    with torch.no_grad():
        torch.onnx.export(
            Export(root).eval(),
            (torch.zeros(1, 16000),),
            target,
            dynamo=False,
            input_names=["samples"],
            output_names=["logits"],
            dynamic_axes={"samples": {1: "samples_16k"}, "logits": {1: "frames"}},
            opset_version=18,
        )
    import_module("onnx").checker.check_model(str(target))
    notice = out / "NOTICE"
    notice.write_text(
        f"{MODEL}@{REVISION} by prj-beatrice, based on rinna/japanese-hubert-base "
        "by rinna. Converted to FP32 ONNX (logits).\n"
        "Apache-2.0 https://www.apache.org/licenses/LICENSE-2.0\n",
        encoding="utf-8",
        newline="\n",
    )
    manifest = {
        "model": MODEL,
        "revision": REVISION,
        "inputs": INPUTS,
        "sha256": digest(target),
        "NOTICE": digest(notice),
        "license": "Apache-2.0",
        "vocab": json.loads((root / "vocab.json").read_bytes()),
        "stride": 320,
        "precision": "fp32",
        "output": "logits",
    }
    (out / "model-manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
        newline="\n",
    )


if __name__ == "__main__":
    main()
