#!/usr/bin/env python3
"""Draws a tmux capture of the Fiber terminal as a PNG.

    python3 -I render.py <frame.ansi> <out.png>

`frame.ansi` is `tmux capture-pane -e -p` output: 48 rows of SGR text for a
160-column terminal. The script builds one SVG (a rectangle per run of
background, a <text> per run of glyphs, each glyph placed at its own cell
column so the font's widths never move a column), then loads librsvg and
cairo through ctypes and writes the PNG. It needs Python 3's standard
library, librsvg-2, libcairo and DejaVu Sans Mono; it installs nothing.

The block elements U+2580 to U+259F are drawn as filled rectangles, as a
terminal draws them, not as font glyphs.
"""

import ctypes
import ctypes.util
import sys
import unicodedata

COLS = 160
ROWS = 48
CELL_W = 14
CELL_H = 28
# DejaVu Sans Mono's advance is 1233/2048 em, so this size makes it 14 px.
FONT_SIZE = CELL_W * 2048 / 1233
FONT_FAMILY = "DejaVu Sans Mono"
# Set once for every row: the cell's top plus the font's ascent, with the
# line box (1.164 em) centred in the 28 px cell.
BASELINE = 22

# The terminal's own default colours, for cells that name none. They differ
# from the dark theme's `panel` tint (12, 12, 17) and `surface` tint
# (26, 26, 34), so a tinted card still reads against the bare background.
DEFAULT_FG = (229, 229, 229)
DEFAULT_BG = (0, 0, 0)
# A dim cell draws its foreground this far toward its background.
DIM_MIX = 0.5

ANSI16 = [
    (0, 0, 0), (205, 49, 49), (13, 188, 121), (229, 229, 16),
    (36, 114, 200), (188, 63, 188), (17, 168, 205), (229, 229, 229),
    (102, 102, 102), (241, 76, 76), (35, 209, 139), (245, 245, 67),
    (59, 142, 234), (214, 112, 214), (41, 184, 219), (255, 255, 255),
]

# Block elements as fractions of the cell: (x0, y0, x1, y1, opacity).
HALF = 0.5
BLOCKS = {
    0x2580: [(0, 0, 1, HALF, 1)],
    0x2590: [(HALF, 0, 1, 1, 1)],
    0x2591: [(0, 0, 1, 1, 0.25)],
    0x2592: [(0, 0, 1, 1, 0.5)],
    0x2593: [(0, 0, 1, 1, 0.75)],
    0x2594: [(0, 0, 1, 1 / 8, 1)],
    0x2595: [(7 / 8, 0, 1, 1, 1)],
}
for _n in range(1, 9):  # U+2581 to U+2588: the lower n eighths
    BLOCKS[0x2580 + _n] = [(0, 1 - _n / 8, 1, 1, 1)]
for _n in range(1, 8):  # U+2589 to U+258F: the left (8 - n) eighths
    BLOCKS[0x2588 + _n] = [(0, 0, 1 - _n / 8, 1, 1)]
_QUADRANTS = {  # U+2596 to U+259F: lower-left, lower-right, upper-left, upper-right
    0x2596: "LL", 0x2597: "LR", 0x2598: "UL", 0x2599: "UL LL LR",
    0x259A: "UL LR", 0x259B: "UL UR LL", 0x259C: "UL UR LR",
    0x259D: "UR", 0x259E: "UR LL", 0x259F: "UR LL LR",
}
_QUARTER = {"UL": (0, 0, HALF, HALF), "UR": (HALF, 0, 1, HALF),
            "LL": (0, HALF, HALF, 1), "LR": (HALF, HALF, 1, 1)}
for _code, _parts in _QUADRANTS.items():
    BLOCKS[_code] = [_QUARTER[p] + (1,) for p in _parts.split()]


class Failure(Exception):
    """A frame or a C call that cannot be drawn."""


def palette256(n):
    if n < 16:
        return ANSI16[n]
    if n < 232:
        n -= 16
        levels = (0, 95, 135, 175, 215, 255)
        return (levels[n // 36], levels[n // 6 % 6], levels[n % 6])
    grey = 8 + (n - 232) * 10
    return (grey, grey, grey)


class Style:
    __slots__ = ("fg", "bg", "bold", "dim", "italic", "reverse", "underline")

    def __init__(self):
        self.reset()

    def reset(self):
        self.fg = None
        self.bg = None
        self.bold = self.dim = self.italic = self.reverse = self.underline = False

    def key(self):
        return (self.fg, self.bg, self.bold, self.dim, self.italic,
                self.reverse, self.underline)

    def colours(self):
        fg = self.fg or DEFAULT_FG
        bg = self.bg or DEFAULT_BG
        if self.reverse:
            fg, bg = bg, fg
        return fg, bg


def apply_sgr(style, params, state):
    """Applies one SGR sequence. `state["truecolour"]` records a 24-bit colour."""
    parts = params.split(";") if params else ["0"]
    i = 0
    while i < len(parts):
        part = parts[i]
        i += 1
        if ":" in part:
            # `38:2::r:g:b` or `38:5:n`: the colour is inside this one part.
            sub = [int(p) if p else 0 for p in part.split(":")]
            if sub[0] in (38, 48) and len(sub) >= 3 and sub[1] in (2, 5):
                colour = take_colour(sub[1:], state)
                set_colour(style, sub[0], colour)
            elif sub[0] == 4:
                style.underline = sub[-1] != 0
            continue
        c = int(part) if part else 0
        if c in (38, 48):
            kind = int(parts[i]) if i < len(parts) and parts[i] else -1
            need = 3 if kind == 2 else 1
            if kind not in (2, 5) or i + need > len(parts) - 1:
                raise Failure("an unreadable extended colour sequence")
            values = [int(p) if p else 0 for p in parts[i:i + 1 + need]]
            i += 1 + need
            set_colour(style, c, take_colour(values, state))
        elif c == 0:
            style.reset()
        elif c == 1:
            style.bold = True
        elif c == 2:
            style.dim = True
        elif c == 3:
            style.italic = True
        elif c == 4:
            style.underline = True
        elif c == 7:
            style.reverse = True
        elif c == 22:
            style.bold = style.dim = False
        elif c == 23:
            style.italic = False
        elif c == 24:
            style.underline = False
        elif c == 27:
            style.reverse = False
        elif 30 <= c <= 37:
            style.fg = ANSI16[c - 30]
        elif c == 39:
            style.fg = None
        elif 40 <= c <= 47:
            style.bg = ANSI16[c - 40]
        elif c == 49:
            style.bg = None
        elif 90 <= c <= 97:
            style.fg = ANSI16[c - 90 + 8]
        elif 100 <= c <= 107:
            style.bg = ANSI16[c - 100 + 8]
        # Every other code is ignored.


def take_colour(values, state):
    """A colour from `[2, ..., r, g, b]` (24-bit) or `[5, n]` (256-colour)."""
    if values[0] == 5:
        return palette256(values[1] & 255)
    if len(values) < 4:
        raise Failure("a truncated 24-bit colour sequence")
    state["truecolour"] = True
    return tuple(max(0, min(255, v)) for v in values[-3:])


def set_colour(style, code, colour):
    if code == 38:
        style.fg = colour
    else:
        style.bg = colour


def cell_width(ch):
    if unicodedata.combining(ch) or unicodedata.category(ch) in ("Mn", "Me", "Cf"):
        return 0
    return 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1


def parse_row(line, state):
    """One row's cells: a list of COLS (char, style key) pairs."""
    style = Style()
    cells = []
    i = 0
    while i < len(line):
        ch = line[i]
        if ch == "\x1b":
            if line.startswith("[", i + 1):
                j = i + 2
                while j < len(line) and not ("@" <= line[j] <= "~"):
                    j += 1
                if j >= len(line):
                    raise Failure("an unterminated escape sequence")
                if line[j] == "m":
                    apply_sgr(style, line[i + 2:j], state)
                i = j + 1
            else:
                i += 2  # another two-byte escape: ignored
            continue
        i += 1
        width = cell_width(ch)
        if width == 0:
            continue
        cells.append((ch, style.key()))
        if width == 2:
            cells.append(("", style.key()))  # the wide glyph's second cell
    if len(cells) > COLS:
        raise Failure(f"a row of {len(cells)} cells, not at most {COLS}")
    pad = (" ", Style().key())
    return cells + [pad] * (COLS - len(cells))


def style_from_key(key):
    s = Style()
    s.fg, s.bg, s.bold, s.dim, s.italic, s.reverse, s.underline = key
    return s


def hexcolour(rgb):
    return "#%02x%02x%02x" % rgb


def mix(fg, bg, amount):
    return tuple(round(f * amount + b * (1 - amount)) for f, b in zip(fg, bg))


def escape(text):
    return text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def build_svg(rows):
    width, height = COLS * CELL_W, ROWS * CELL_H
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'viewBox="0 0 {width} {height}">',
        f'<rect width="{width}" height="{height}" fill="{hexcolour(DEFAULT_BG)}"/>',
        '<g shape-rendering="crispEdges">',
    ]
    # Backgrounds: one rectangle per run of equal background.
    for y, row in enumerate(rows):
        x = 0
        while x < COLS:
            bg = style_from_key(row[x][1]).colours()[1]
            end = x + 1
            while end < COLS and style_from_key(row[end][1]).colours()[1] == bg:
                end += 1
            if bg != DEFAULT_BG:
                out.append(
                    f'<rect x="{x * CELL_W}" y="{y * CELL_H}" '
                    f'width="{(end - x) * CELL_W}" height="{CELL_H}" fill="{hexcolour(bg)}"/>'
                )
            x = end
    # Block elements and underlines: rectangles over the backgrounds.
    for y, row in enumerate(rows):
        for x, (ch, key) in enumerate(row):
            if not ch:
                continue
            style = style_from_key(key)
            fg, bg = style.colours()
            if style.dim:
                fg = mix(fg, bg, DIM_MIX)
            code = ord(ch)
            for x0, y0, x1, y1, opacity in BLOCKS.get(code, ()):
                rx, ry = x * CELL_W + x0 * CELL_W, y * CELL_H + y0 * CELL_H
                rw, rh = (x1 - x0) * CELL_W, (y1 - y0) * CELL_H
                shade = "" if opacity == 1 else f' fill-opacity="{opacity}"'
                out.append(
                    f'<rect x="{rx:g}" y="{ry:g}" width="{rw:g}" height="{rh:g}" '
                    f'fill="{hexcolour(fg)}"{shade}/>'
                )
            if style.underline and ch != " ":
                out.append(
                    f'<rect x="{x * CELL_W}" y="{y * CELL_H + CELL_H - 3}" '
                    f'width="{CELL_W}" height="1" fill="{hexcolour(fg)}"/>'
                )
    out.append("</g>")
    # Glyphs: one <text> per run of equal style, each glyph at its own x.
    for y, row in enumerate(rows):
        x = 0
        while x < COLS:
            ch, key = row[x]
            if not ch or ch == " " or 0x2580 <= ord(ch) <= 0x259F:
                x += 1
                continue
            run = []
            end = x
            while end < COLS:
                c2, k2 = row[end]
                if not c2:
                    end += 1
                    continue
                if k2 != key or c2 == " " or 0x2580 <= ord(c2) <= 0x259F:
                    break
                run.append((end, c2))
                end += 1
            style = style_from_key(key)
            fg, bg = style.colours()
            if style.dim:
                fg = mix(fg, bg, DIM_MIX)
            xs = " ".join(str(col * CELL_W) for col, _ in run)
            attrs = f'fill="{hexcolour(fg)}"'
            if style.bold:
                attrs += ' font-weight="bold"'
            if style.italic:
                attrs += ' font-style="italic"'
            text = escape("".join(c for _, c in run))
            out.append(f'<text x="{xs}" y="{y * CELL_H + BASELINE}" {attrs}>{text}</text>')
            x = end
    # The font applies to the whole drawing.
    out.insert(
        2,
        f'<style>text {{ font-family: "{FONT_FAMILY}", monospace; '
        f"font-size: {FONT_SIZE:.4f}px; white-space: pre; }}</style>",
    )
    out.append("</svg>")
    return "\n".join(out)


def load(*names):
    for name in names:
        try:
            return ctypes.CDLL(name)
        except OSError:
            continue
    raise Failure("cannot load " + " or ".join(names))


class Rectangle(ctypes.Structure):
    _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double),
                ("width", ctypes.c_double), ("height", ctypes.c_double)]


def write_png(svg, path, width, height):
    rsvg = load("librsvg-2.so.2", "librsvg-2.2.dylib", ctypes.util.find_library("rsvg-2") or "")
    cairo = load("libcairo.so.2", "libcairo.2.dylib", ctypes.util.find_library("cairo") or "")
    gobject = load("libgobject-2.0.so.0", "libgobject-2.0.0.dylib",
                   ctypes.util.find_library("gobject-2.0") or "")

    rsvg.rsvg_handle_new_from_data.argtypes = [
        ctypes.c_char_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_void_p)]
    rsvg.rsvg_handle_new_from_data.restype = ctypes.c_void_p
    rsvg.rsvg_handle_render_document.argtypes = [
        ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(Rectangle),
        ctypes.POINTER(ctypes.c_void_p)]
    rsvg.rsvg_handle_render_document.restype = ctypes.c_int
    cairo.cairo_image_surface_create.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_int]
    cairo.cairo_image_surface_create.restype = ctypes.c_void_p
    cairo.cairo_surface_status.argtypes = [ctypes.c_void_p]
    cairo.cairo_surface_status.restype = ctypes.c_int
    cairo.cairo_create.argtypes = [ctypes.c_void_p]
    cairo.cairo_create.restype = ctypes.c_void_p
    cairo.cairo_status.argtypes = [ctypes.c_void_p]
    cairo.cairo_status.restype = ctypes.c_int
    cairo.cairo_surface_write_to_png.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    cairo.cairo_surface_write_to_png.restype = ctypes.c_int
    cairo.cairo_destroy.argtypes = [ctypes.c_void_p]
    cairo.cairo_destroy.restype = None
    cairo.cairo_surface_destroy.argtypes = [ctypes.c_void_p]
    cairo.cairo_surface_destroy.restype = None
    gobject.g_object_unref.argtypes = [ctypes.c_void_p]
    gobject.g_object_unref.restype = None

    data = svg.encode("utf-8")
    error = ctypes.c_void_p()
    handle = rsvg.rsvg_handle_new_from_data(data, len(data), ctypes.byref(error))
    if not handle:
        raise Failure("librsvg could not read the SVG")
    surface = cairo.cairo_image_surface_create(1, width, height)  # CAIRO_FORMAT_RGB24
    if cairo.cairo_surface_status(surface) != 0:
        raise Failure("cairo could not make a surface")
    context = cairo.cairo_create(surface)
    if cairo.cairo_status(context) != 0:
        raise Failure("cairo could not make a context")
    viewport = Rectangle(0, 0, width, height)
    if not rsvg.rsvg_handle_render_document(handle, context, ctypes.byref(viewport),
                                            ctypes.byref(error)):
        raise Failure("librsvg could not render the SVG")
    status = cairo.cairo_surface_write_to_png(surface, path.encode())
    if status != 0:
        raise Failure(f"cairo could not write the PNG (status {status})")
    cairo.cairo_destroy(context)
    cairo.cairo_surface_destroy(surface)
    gobject.g_object_unref(handle)


def main(argv):
    if len(argv) != 3:
        print("usage: render.py <frame.ansi> <out.png>", file=sys.stderr)
        return 2
    try:
        with open(argv[1], encoding="utf-8") as source:
            lines = source.read().split("\n")
        if lines and lines[-1] == "":
            lines.pop()
        if len(lines) != ROWS:
            raise Failure(f"{len(lines)} rows, not {ROWS}")
        state = {"truecolour": False}
        rows = [parse_row(line, state) for line in lines]
        if not state["truecolour"]:
            raise Failure("no 24-bit colour in the frame")
        write_png(build_svg(rows), argv[2], COLS * CELL_W, ROWS * CELL_H)
    except Failure as failure:
        print(f"render.py: {failure}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
