#!/usr/bin/env python3
"""Writes out every include_bytes! in Rust files as a byte-string literal, in place.

Rattle has no include_bytes!, so a crate ported from crates.io that embeds files gets their bytes written into its
source instead. Each call becomes `/* bytes of PATH */ b"..."`, which has the same type, `&'static [u8; N]`, and names
the file it came from. Printable ASCII is kept as it is, so a PEM file stays readable; other bytes are `\\xNN`. Long
literals are wrapped with `\\` at the end of a line, which Rust and Rattle read as nothing, along with the next line's
indentation.

A path is read from the directory of the file that names it, as include_bytes! does; a call in a comment, such as a
doc example, is left as it is. A macro that wraps include_bytes!(concat!(DIR, $name)) can be written out at its calls
with `--macro NAME=DIR`, DIR again from the file's directory; the macro's own definition is left for the caller to
remove.

Usage: write-out-bytes.py [--macro NAME=DIR]... FILE...
"""

import os
import re
import sys

WIDTH = 100


def literal(data, indent):
    """`data` as a byte-string literal whose lines continue at `indent`."""
    pieces = []
    for byte in data:
        if byte == 0x22:
            pieces.append('\\"')
        elif byte == 0x5C:
            pieces.append("\\\\")
        elif byte == 0x0A:
            pieces.append("\\n")
        elif 0x20 <= byte < 0x7F:
            pieces.append(chr(byte))
        else:
            pieces.append("\\x%02x" % byte)
    lines, line = [], ""
    for index, piece in enumerate(pieces):
        # A continued line loses its leading whitespace, so a space that would start one is escaped.
        if line == "" and lines and piece == " ":
            piece = "\\x20"
        line += piece
        ends_text_line = piece == "\\n" and index + 1 < len(pieces)
        if len(line) >= WIDTH or ends_text_line:
            lines.append(line)
            line = ""
    if line or not lines:
        lines.append(line)
    if len(lines) == 1:
        return 'b"%s"' % lines[0]
    return 'b"' + ("\\\n" + indent).join(lines) + '"'


def indent_of(text, position):
    start = text.rfind("\n", 0, position) + 1
    leading = re.match(r"[ \t]*", text[start:position]).group(0)
    return leading + "    "


def write_out(path, macros):
    with open(path, encoding="utf-8") as source:
        text = source.read()
    directory = os.path.dirname(os.path.abspath(path))
    patterns = [(re.compile(r'include_bytes!\(\s*"([^"]+)"\s*,?\s*\)'), "")]
    for name, prefix in macros:
        patterns.append((re.compile(re.escape(name) + r'!\(\s*"([^"]+)"\s*,?\s*\)'), prefix))
    count = 0
    for pattern, prefix in patterns:
        out, last = [], 0
        for match in pattern.finditer(text):
            line_start = text.rfind("\n", 0, match.start()) + 1
            if text[line_start:match.start()].lstrip().startswith("//"):
                continue  # A doc example's include_bytes! is never compiled.
            relative = prefix + match.group(1)
            with open(os.path.join(directory, relative), "rb") as included:
                data = included.read()
            out.append(text[last:match.start()])
            out.append("/* bytes of %s */ %s" % (relative, literal(data, indent_of(text, match.start()))))
            last = match.end()
            count += 1
        out.append(text[last:])
        text = "".join(out)
    with open(path, "w", encoding="utf-8") as source:
        source.write(text)
    return count


def main(arguments):
    macros, files = [], []
    while arguments:
        argument = arguments.pop(0)
        if argument == "--macro":
            name, _, prefix = arguments.pop(0).partition("=")
            macros.append((name, prefix))
        else:
            files.append(argument)
    if not files:
        print(__doc__.strip().splitlines()[-1], file=sys.stderr)
        return 2
    for path in files:
        print("%s: %d written out" % (path, write_out(path, macros)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
