#!/usr/bin/env python3
"""Lists what a reader checks for constant time in a binary's machine code.

    tools/branches.py BINARY PATTERN... [--full]

For every function in BINARY whose symbol matches one of the PATTERNs (Python regular expressions, searched
anywhere in the name), it prints the function's address and size, then each instruction whose timing or address can
depend on a value:

  jump    a conditional jump, with its target and the last instruction before it that sets the flags; a jump
          back is usually a loop
  call    a call, with its target's name
  index   a memory operand with an index register, as in (%rax,%rcx,8)
  divide  div or idiv, whose time depends on the operands

and a line of counts. Plain moves through a base register are left out, since their address is a pointer, not data.
With --full it prints the whole disassembly of each function as well.

None of this decides anything: a reader still has to see that every jump, call and index is on a public value, such
as a loop counter, a length, or the stack check at the top of a function. `tools/README.md` says how to run it on the
test harnesses and what was found.
"""

import re
import subprocess
import sys

JUMP = re.compile(r"^j(?!mp)[a-z]+$")
# Instructions whose flags a conditional jump may test.
FLAGS = re.compile(r"^(cmp|test|add|sub|and|or|xor|inc|dec|neg|adc|sbb|bt|shl|shr|sar|imul|mul)[bwlq]?$")
PREFIXES = {"rex", "lock", "rep", "repz", "repnz", "repe", "repne", "notrack", "bnd", "data16", "cs", "ds", "es", "ss"}
INDEX = re.compile(r"\((%[a-z0-9]+)?,%[a-z0-9]+(,[1248])?\)")


def symbols(binary):
    """(address, size, name) of every function in the binary, sorted by address."""
    out = subprocess.run(["nm", "-S", "--defined-only", "-C", binary], capture_output=True, text=True, check=True).stdout
    found = []
    for line in out.splitlines():
        parts = line.split(" ", 3)
        if len(parts) == 4 and parts[2] in "tTwW":
            found.append((int(parts[0], 16), int(parts[1], 16), parts[3]))
        elif len(parts) == 3 and parts[1] in "tTwW":
            found.append((int(parts[0], 16), 0, parts[2]))
    found.sort()
    # Symbols without a size end where the next one starts.
    sized = []
    for i, (address, size, name) in enumerate(found):
        if size == 0 and i + 1 < len(found):
            size = found[i + 1][0] - address
        sized.append((address, size, name))
    return sized


def disassemble(binary, start, stop):
    out = subprocess.run(
        ["objdump", "-d", "-C", "--no-show-raw-insn", "--start-address=%#x" % start, "--stop-address=%#x" % stop, binary],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    lines = []
    for line in out.splitlines():
        match = re.match(r"^\s*([0-9a-f]+):\s+(\S+)\s*(.*)$", line)
        if match:
            mnemonic, operands = match.group(2), match.group(3).strip()
            # A prefix such as `rex` stands before the instruction's own name.
            while (mnemonic in PREFIXES or mnemonic.startswith("rex.")) and operands:
                parts = operands.split(None, 1)
                mnemonic, operands = parts[0], parts[1] if len(parts) > 1 else ""
            lines.append((int(match.group(1), 16), mnemonic, operands))
    return lines


def relative(text, address, size):
    """Addresses inside the function as offsets from its start, and the rest by name, so that a listing stays the same
    when unrelated code moves."""
    def inside(match):
        target = int(match.group(1), 16)
        if address <= target < address + size:
            return "+%#x" % (target - address)
        return ""
    text = re.sub(r"\b([0-9a-f]{4,}) (?=<)", lambda m: inside(m) + " ", text)
    text = re.sub(r"^ ", "", text)
    text = re.sub(r"<[^>]*\+0x[0-9a-f]+>", "", text)
    text = re.sub(r"#\s*[0-9a-f]+ <[^>]*>", "", text)
    return re.sub(r"\s+", " ", text).strip()


def report(binary, address, size, name, full):
    lines = disassemble(binary, address, address + size)
    print("== %s  (%d bytes, %d instructions)" % (name, size, len(lines)))
    counts = {"jump": 0, "call": 0, "index": 0, "divide": 0}
    flags = "?"
    for at, mnemonic, operands in lines:
        kind = None
        shown = relative(operands, address, size)
        if JUMP.match(mnemonic):
            kind = "jump"
            target = re.match(r"([0-9a-f]+)", operands)
            where = "?"
            if target:
                destination = int(target.group(1), 16)
                where = "back" if destination <= at else "forward"
                if not address <= destination < address + size:
                    where = "out"
            shown = "%s  (%s, after %s)" % (shown, where, flags)
        elif mnemonic.startswith("call"):
            kind = "call"
        elif mnemonic in ("div", "idiv", "divq", "idivq", "divl", "idivl"):
            kind = "divide"
        elif INDEX.search(operands) and not mnemonic.startswith("lea") and not mnemonic.startswith("nop"):
            kind = "index"
        if kind:
            counts[kind] += 1
        if kind or full:
            print("  %-6s +%#05x: %s %s" % (kind or "", at - address, mnemonic, shown))
        if FLAGS.match(mnemonic):
            flags = "%s %s" % (mnemonic, shown)
    print("  -- %d jumps, %d calls, %d indexed accesses, %d divisions" % (counts["jump"], counts["call"], counts["index"], counts["divide"]))


def main():
    args = [a for a in sys.argv[1:] if a != "--full"]
    full = "--full" in sys.argv[1:]
    if len(args) < 2:
        print(__doc__.strip(), file=sys.stderr)
        sys.exit(2)
    binary, patterns = args[0], [re.compile(p) for p in args[1:]]
    matched = 0
    for address, size, name in symbols(binary):
        if any(p.search(name) for p in patterns):
            matched += 1
            report(binary, address, size, name, full)
    if matched == 0:
        print("no function matches", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
