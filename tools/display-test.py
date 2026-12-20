"""X11 motion and interaction sample running in an isolated virtual display."""

import ctypes as c
import io
import keyword
import math
import os
import select
import sys
import time
import tokenize
from functools import lru_cache
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

x = c.CDLL("libX11.so")
ptr, word, num = c.c_void_p, c.c_ulong, c.c_int


def xfn(name, ret, *args):
    f = getattr(x, name)
    f.restype = ret
    f.argtypes = args
    return f


width, height, fps = 652, 432, 65
display = xfn("XOpenDisplay", ptr, c.c_char_p)(None)
assert display
root = xfn("XDefaultRootWindow", word, ptr)(display)
window = xfn(
    "XCreateSimpleWindow", word, ptr, word, num, num, num, num, num, word, word
)(display, root, 20, 70, width, height, 0, 0, 0)
gc = xfn("XCreateGC", ptr, ptr, word, word, ptr)(display, window, 0, None)
xfn("XSetGraphicsExposures", num, ptr, ptr, num)(display, gc, 0)
make = xfn("XCreatePixmap", word, ptr, word, num, num, num)
setfg = xfn("XSetForeground", num, ptr, ptr, word)
arc = xfn("XFillArc", num, ptr, word, ptr, num, num, num, num, num, num)
copy = xfn("XCopyArea", num, ptr, word, word, ptr, num, num, num, num, num, num)
flush = xfn("XFlush", num, ptr)
sync = xfn("XSync", num, ptr, num)
visual = xfn("XDefaultVisual", ptr, ptr, num)(display, 0)
create_img = xfn("XCreateImage", ptr, ptr, ptr, num, num, num, ptr, num, num, num, num)
put_img = xfn("XPutImage", num, ptr, word, ptr, ptr, num, num, num, num, num, num)
xfree = xfn("XFree", num, ptr)
pending = xfn("XPending", num, ptr)
next_event = xfn("XNextEvent", num, ptr, ptr)
lookup = xfn("XLookupString", num, ptr, ptr, num, ptr, ptr)


class InputEvent(c.Structure):
    _fields_ = [
        ("type", num),
        ("serial", word),
        ("sent", num),
        ("display", ptr),
        ("window", word),
        ("root", word),
        ("subwindow", word),
        ("time", word),
        ("x", num),
        ("y", num),
        ("x_root", num),
        ("y_root", num),
        ("state", c.c_uint),
        ("button", c.c_uint),
    ]


class ConfigureEvent(c.Structure):
    _fields_ = [
        ("type", num),
        ("serial", word),
        ("sent", num),
        ("display", ptr),
        ("event", word),
        ("window", word),
        ("x", num),
        ("y", num),
        ("width", num),
        ("height", num),
    ]


class SizeHints(c.Structure):
    _fields_ = [
        ("flags", c.c_long),
        ("x", num),
        ("y", num),
        ("w", num),
        ("h", num),
        ("min_width", num),
        ("min_height", num),
        ("rest", num * 11),
    ]


event = (c.c_long * 24)()
coords = InputEvent.from_buffer(event)
config = ConfigureEvent.from_buffer(event)
hints = SizeHints(1 | 16, 20, 70, width, height, 500, 352)
xfn("XSetWMNormalHints", None, ptr, word, ptr)(display, window, c.byref(hints))
xfn("XStoreName", num, ptr, word, c.c_char_p)(display, window, b"Display test")
wm_delete = word(
    xfn("XInternAtom", word, ptr, c.c_char_p, num)(display, b"WM_DELETE_WINDOW", 0)
)
xfn("XSetWMProtocols", num, ptr, word, ptr, num)(display, window, c.byref(wm_delete), 1)
xfn("XSelectInput", num, ptr, word, word)(
    display, window, 1 | 4 | 8 | 64 | (1 << 15) | (1 << 17) | (1 << 16)
)
xfn("XMapRaised", num, ptr, word)(display, window)
free_pixmap = xfn("XFreePixmap", num, ptr, word)
base = screen = None


def upload(target, im, xpos=0, ypos=0):
    data = im.tobytes("raw", "BGRX")
    buf = c.c_char_p(data)
    img = create_img(
        display, visual, 24, 2, 0, buf, im.width, im.height, 32, im.width * 4
    )
    assert img
    put_img(display, target, gc, img, 0, 0, xpos, ypos, im.width, im.height)
    xfree(img)


@lru_cache
def font(size, style="Regular"):
    name = "DroidSansMono" if style == "Mono" else "Roboto-" + style
    path = Path("/system/fonts") / (name + ".ttf")
    if not path.is_file():
        fallback = "DejaVuSansMono" if style == "Mono" else "DejaVuSans"
        path = Path(os.environ["PREFIX"]) / "share/fonts/TTF" / (fallback + ".ttf")
    return ImageFont.truetype(str(path), size)


def label(ctx, xpos, ypos, value, size=18, fill="#142722", style="Regular"):
    ctx.text((xpos, ypos), value, fill, font(size, style), anchor="lm")


# Render the actual program text once. Scrolling is a server-side XCopyArea.
source = Path(__file__).read_text()
rows = source.splitlines()
lines = {}
for part in tokenize.generate_tokens(io.StringIO(source).readline):
    row, col = part.start
    if not part.string.strip() or row > len(rows):
        continue
    color = "#e0e8ef"
    if part.type == tokenize.COMMENT:
        color = "#97afbc"
    elif part.type == tokenize.STRING:
        color = "#9ae6bd"
    elif part.type == tokenize.NUMBER:
        color = "#ffd493"
    elif keyword.iskeyword(part.string):
        color = "#f7a7ca"
    elif part.string in ("xfn", "label", "int", "min", "max", "float", "range"):
        color = "#8acbff"
    lines.setdefault(row, []).append((col, part.string, color))


ink = "#102620"
slate = "#4c6860"
line_h = 23
cycle = len(rows) * line_h
mono = font(14, "Mono")
step = mono.getlength("a")
paper = make(display, window, 810, cycle + 768, 24)
im = Image.new("RGB", (810, cycle + 768), "#14212b")
ctx = ImageDraw.Draw(im)
for i in range(len(rows) + 35):
    line = i % len(rows) + 1
    ctx.text((8, i * line_h + 11), str(line).rjust(3), "#8095a7", mono, anchor="lm")
    for col, text, fill in lines.get(line, []):
        if col < 90:
            ctx.text(
                (45 + col * step, i * line_h + 11),
                text[: 90 - col],
                fill,
                mono,
                anchor="lm",
            )
upload(paper, im)
del im, ctx


def button():
    im = Image.new("RGB", (92, 32), "#14212b")
    ctx = ImageDraw.Draw(im)
    ctx.rounded_rectangle((0, 0, 91, 31), 7, fill="#77edc1")
    label(
        ctx, 18 if paused else 24, 16, "Resume" if paused else "Pause", 16, ink, "Bold"
    )
    upload(base, im, split - 113, 23)


def note():
    im = Image.new("RGB", (192, 83), "#f3f7f5")
    ctx = ImageDraw.Draw(im)
    for i, row in enumerate(notes.split("\n")[-3:]):
        label(ctx, 5, 14 + 26 * i, row[-18:], 16, ink, "Mono")
    upload(base, im, split + 17, height - 114)


def resize(w, h):
    global width, height, screen, base, split, grid_end
    if base:
        free_pixmap(display, screen)
        free_pixmap(display, base)
    width, height = w, h
    screen = make(display, window, w, h, 24)
    base = make(display, window, w, h, 24)
    split = w - 240
    grid_end = h - 186
    back = Image.new("RGB", (w, h), "#eaf0ed")
    g = ImageDraw.Draw(back)
    g.rounded_rectangle((12, 12, split - 10, h - 12), 12, fill="#14212b")
    label(g, 26, 39, "display-test.py", 17, "#f5fafc", "Medium")
    g.line([(12, 66), (split - 10, 66)], fill="#354653")
    g.line([(12, h - 51), (split - 10, h - 51)], fill="#354653")
    label(g, 26, h - 32, "Swipe the code to scroll.", 14, "#b6cbd4")
    g.rounded_rectangle((split, 12, w - 12, grid_end), 12, fill="#fff")
    label(g, split + 14, 36, "Pointer", 19, ink, "Bold")
    label(g, split + 14, 62, "Drag the dot or tap the grid.", 14, slate)
    g.rounded_rectangle((split + 12, 82, w - 24, grid_end - 12), 8, fill="#eaf6f0")
    for yy in range(94, grid_end - 16, 18):
        for xx in range(split + 24, w - 26, 18):
            g.ellipse((xx, yy, xx + 2, yy + 2), fill="#9fcbbc")
    g.rounded_rectangle((split, grid_end + 12, w - 12, h - 12), 12, fill="#fff")
    label(g, split + 14, h - 147, "Scratchpad", 19, ink, "Bold")
    label(g, w - 68, h - 147, "Clear", 15, "#006a51", "Medium")
    g.rounded_rectangle(
        (split + 12, h - 119, w - 24, h - 26),
        8,
        fill="#f3f7f5",
        outline="#bacfc6",
        width=1,
    )
    upload(base, back)
    button()
    note()


def dot(xpos, ypos):
    return (
        max(0, min(1, (xpos - split - 28) / 172)),
        max(0, min(1, (ypos - 98) / (grid_end - 126))),
    )


connection = xfn("XConnectionNumber", num, ptr)(display)
last = last_report = time.monotonic()
phase = offset = 0
paused = False
drag = spot = None
notes = ""
count = actions = 0
session = Path(os.environ["TRD_STATE"]) / "watching"
active = False
visible = True
check = 0
resize(width, height)
sync(display, 0)
while True:
    now = time.monotonic()
    if now >= check:
        active = session.exists()
        check = now + 0.25
    dt = min(0.08, now - last)
    last = now
    if not paused:
        offset = (offset + dt * 156) % cycle
    if not spot:
        phase += dt
    dimensions = None
    while pending(display):
        next_event(display, event)
        kind = coords.type
        xx, yy = coords.x, coords.y
        if kind == 33 and event[7] == wm_delete.value:
            sys.exit(0)
        if kind == 22:
            dimensions = (config.width, config.height)
        elif kind == 15:
            visible = event[5] != 2
        elif kind in (18, 19):
            visible = kind == 19
            drag = None
        elif kind == 4:
            actions += 1
            if coords.button in (4, 5):
                offset = (offset + (69 if coords.button == 5 else -69)) % cycle
                paused = True
                button()
            elif coords.button != 1:
                continue
            elif xx < split and yy <= 66:
                paused = not paused
                button()
            elif xx < split:
                drag = ("code", yy, offset)
                paused = True
                button()
            elif 82 <= yy <= grid_end:
                spot = dot(xx, yy)
                drag = ("dot",)
            elif xx > width - 84 and height - 172 <= yy <= height - 120:
                notes = ""
                note()
        elif kind == 5:
            drag = None
        elif kind == 6 and drag:
            if drag[0] == "dot":
                spot = dot(xx, yy)
            else:
                offset = (drag[2] + drag[1] - yy) % cycle
        elif kind == 2:
            buf = c.create_string_buffer(32)
            sym = word(0)
            n = lookup(event, buf, 31, c.byref(sym), None)
            actions += 1
            if sym.value == 0xFF08:
                notes = notes[:-1]
            elif sym.value in (0xFF0D, 0xFF8D):
                notes += "\n"
            elif sym.value == 0xFF1B:
                spot = None
            elif n and buf.value.isascii() and buf.value.decode().isprintable():
                if len(notes.split("\n")[-1]) >= 18:
                    notes += "\n"
                notes += buf.value.decode()
            notes = "\n".join(notes.split("\n")[-3:])
            note()
    if dimensions and dimensions != (width, height):
        resize(*dimensions)
    if visible:
        copy(display, base, screen, gc, 0, 0, width, height, 0, 0)
        copy(
            display, paper, screen, gc, 0, int(offset), split - 26, height - 118, 14, 67
        )
        dx, dy = spot or (
            0.5 + 0.48 * math.sin(phase * 2),
            0.5 + 0.48 * math.sin(phase * 3),
        )
        px = int(split + 28 + 172 * dx)
        py = int(98 + (grid_end - 126) * dy)
        setfg(display, gc, 0x00795E)
        arc(display, screen, gc, px - 14, py - 14, 28, 28, 0, 360 * 64)
        setfg(display, gc, 0xA2FFDC)
        arc(display, screen, gc, px - 5, py - 5, 10, 10, 0, 360 * 64)
        copy(display, screen, window, gc, 0, 0, width, height, 0, 0)
        flush(display)
        count += 1
    if now - last_report >= 10:
        if active:
            print(
                "X11",
                round(count / (now - last_report), 1),
                "updates/s",
                actions,
                "inputs",
            )
        count = 0
        last_report = now
    period = 1 / fps if active and visible and not (paused and spot) else 0.25
    if not pending(display):
        select.select([connection], [], [], max(0, period - (time.monotonic() - now)))
