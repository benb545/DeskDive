#!/usr/bin/env python3
"""Re-extract Jupie's character code from the HTML prototype, byte for byte.

    python3 -I assets/jupie/extract.py "/path/to/Jupie overlay prototype.html"

Writes assets/jupie/character.js (the body of the prototype's first <script>
element that defines `class Jupie`, unchanged) and assets/jupie/SOURCE (the
hashes of both). It refuses to write anything if the class lost a member the
page bridge relies on, so a prototype edit that renames the API fails here and
not in the overlay. The prototype file itself is only read.
"""
import hashlib
import pathlib
import re
import sys

# Every member of the class that bridge.js or the native host touches.
REQUIRED = [
    b"class Jupie",
    b"window.Jupie = Jupie;",
    b"setState(s)",
    b"setLevel(v)",
    b"lookAt(x, y)",
    b"blink(double)",
    b"spin(opts = {})",
    b"laugh()",
    b"express(name, dur)",
    b"resize()",
    b"this.gazeLock",
    b"this.calm",
    b"this.auto",
    b"this.follow",
    b"this.sparkBoost",
    b"this.exprT",
    b"this.exprEnd",
    b"this.blinkAt",
    b"this.spinAt",
    b"this.laughAt",
    b"requestAnimationFrame(n => this.frame(n))",
]


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    source = pathlib.Path(sys.argv[1]).read_bytes()
    body = None
    for match in re.finditer(rb"<script>(.*?)</script>", source, re.S):
        if b"class Jupie" in match.group(1):
            body = match.group(1)
            break
    if body is None:
        print("no <script> element defines class Jupie", file=sys.stderr)
        return 1
    missing = [name.decode() for name in REQUIRED if name not in body]
    if missing:
        print("the class no longer has: " + ", ".join(missing), file=sys.stderr)
        return 1
    here = pathlib.Path(__file__).resolve().parent
    (here / "character.js").write_bytes(body)
    (here / "SOURCE").write_text(
        "Extracted by assets/jupie/extract.py. Do not edit character.js by hand.\n"
        f"prototype sha256 {hashlib.sha256(source).hexdigest()}\n"
        f"character.js sha256 {hashlib.sha256(body).hexdigest()}\n"
        f"character.js bytes {len(body)}\n"
    )
    print(f"character.js: {len(body)} bytes from {sys.argv[1]}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
