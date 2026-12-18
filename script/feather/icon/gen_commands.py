"""Writes candidate-{a,b,c}.json: PhotoCraft command scripts (list of {cmd, params}).
Feather geometry is authored upright (tip up) and rotated here, so the JSON holds final coordinates."""
import json, math, pathlib

def rot(pt, deg, cx, cy, scale=1.0):
    t = math.radians(deg)
    c, s = math.cos(t), math.sin(t)
    x, y = pt[0] * scale, pt[1] * scale
    return [round(cx + x * c - y * s, 1), round(cy + x * s + y * c, 1)]

def knot(anchor, i=None, o=None):
    return {"anchor": anchor, "in": i or anchor, "out": o or anchor, "smooth": False}

def vane(deg, cx, cy, scale, length=1.0):
    """Closed leaf outline, tip at local (0,-340*length). Notch cut on the right edge as a separate subtract subpath."""
    r = lambda p: rot(p, deg, cx, cy, scale)
    tip, base = (0, -360 * length), (0, 330)
    right = [knot(r(base), o=r((175, 160))), knot(r(tip), i=r((200, -170)))]
    left = [knot(r(tip), o=r((-200, -170))), knot(r(base), i=r((-175, 160)))]
    outline = {"closed": True, "op": "combine", "knots": [right[0], right[1], left[0], left[1]]}
    notch = {"closed": True, "op": "subtract", "knots": [
        knot(r((300, -170))), knot(r((72, -30))), knot(r((300, 100)))]}
    notch2 = {"closed": True, "op": "subtract", "knots": [
        knot(r((-300, 10))), knot(r((-80, 130))), knot(r((-300, 250)))]}
    return {"subpaths": [outline, notch, notch2], "fillRule": "nonzero"}

def shaft(deg, cx, cy, scale, y0=-330, y1=480, w0=34, w1=54):
    r = lambda p: rot(p, deg, cx, cy, scale)
    return {"subpaths": [{"closed": True, "op": "combine", "knots": [
        knot(r((-w0 / 2, y0))), knot(r((w0 / 2, y0))), knot(r((w1 / 2, y1))), knot(r((-w1 / 2, y1)))]}]}

TILE = {"cmd": "shape.create", "params": {
    "kind": "roundedRect", "rect": [64, 64, 896, 896], "radii": 197, "name": "Tile",
    "fill": {"gradient": {"stops": [[0, "#37474F"], [1, "#0F111A"]], "angle": 270, "style": "linear"}}}}

def fill_path(name, path, fill):
    return {"cmd": "shape.create", "params": {"kind": "path", "name": name, "path": path, "fill": fill}}

def save(name, cmds):
    pathlib.Path(f"candidate-{name}.json").write_text(json.dumps(cmds, indent=1))

# A: feather at 45 degrees, quill extends past the vane
save("a", [TILE,
    fill_path("Vane", vane(45, 545, 495, 1.15), "#009688"),
    fill_path("Shaft", shaft(45, 545, 495, 1.15, y1=440, w0=40, w1=60), "#80CBC4")])

# B: feather up-right, shaft ends in a caret (I-beam)
def caret(x, y, h=250, bar=44, serif=150, st=40):
    def rect(x0, y0, x1, y1):
        return {"closed": True, "op": "combine", "knots": [knot([x0, y0]), knot([x1, y0]), knot([x1, y1]), knot([x0, y1])]}
    return {"subpaths": [rect(x - bar / 2, y, x + bar / 2, y + h),
                         rect(x - serif / 2, y, x + serif / 2, y + st),
                         rect(x - serif / 2, y + h - st, x + serif / 2, y + h)], "fillRule": "nonzero"}
save("b", [TILE,
    fill_path("Vane", vane(45, 640, 340, 0.85), "#009688"),
    fill_path("Shaft", shaft(45, 640, 340, 0.85, y0=-330, y1=490, w0=40, w1=60), "#80CBC4"),
    fill_path("Caret", caret(345, 640, h=240, bar=50, serif=150, st=44), "#FFCB6B")])

# C: outline quill, no tile
def outline_cmd(name, path, width):
    return {"cmd": "shape.create", "params": {"kind": "path", "name": name, "path": path, "fill": None,
        "stroke": {"width": width, "color": "#009688", "align": "center", "cap": "round", "join": "round"}}}
r = lambda p: rot(p, 45, 520, 500, 1.1)
shaft_open = {"subpaths": [{"closed": False, "op": "combine", "knots": [knot(r((0, -250))), knot(r((0, 420)))]}]}
vane_c = vane(45, 520, 500, 1.1)
vane_c["subpaths"] = vane_c["subpaths"][:1]
save("c", [outline_cmd("VaneOutline", vane_c, 80), outline_cmd("Shaft", shaft_open, 80)])

# D1/D2: candidate A's feather in front of an illustrated code screen.
FEATHER = [fill_path("Vane", vane(45, 545, 495, 1.15), "#009688"),
           fill_path("Shaft", shaft(45, 545, 495, 1.15, y1=440, w0=40, w1=60), "#80CBC4")]
HALO = {"cmd": "shape.create", "params": {"kind": "path", "name": "FeatherHalo",
    "path": {"subpaths": [vane(45, 545, 495, 1.15)["subpaths"][0]], "fillRule": "nonzero"},
    "fill": "#0F111A", "stroke": {"width": 15, "color": "#0F111A", "opacity": 90, "align": "outside", "join": "round"}}}

def rgba(hexcolor, alpha):
    return [round(int(hexcolor[i:i + 2], 16) / 255, 4) for i in (1, 3, 5)] + [round(alpha / 255, 4)]

def bar(name, x, y, w, color, h=44, alpha=150):
    return {"cmd": "shape.create", "params": {"kind": "roundedRect", "name": name, "rect": [x, y, w, h],
        "radii": h // 2, "fill": rgba(color, alpha)}}

def lines(x0, y0, pitch, widths, indents, colors, h=44):
    return [bar(f"Line{i}", x0 + ind * 56, y0 + i * pitch, w, c, h)
            for i, (w, ind, c) in enumerate(zip(widths, indents, colors))]

COLORS = ["#C792EA", "#82AAFF", "#C3E88D", "#F78C6C", "#546E7A"]
save("d1", [TILE] + lines(150, 190, 120, [380, 520, 440, 600, 320, 420], [0, 1, 1, 2, 1, 0],
        COLORS + ["#82AAFF"], h=50) + [HALO] + FEATHER)

def panel_rect(name, rect, radii, fill):
    return {"cmd": "shape.create", "params": {"kind": "roundedRect", "name": name, "rect": rect, "radii": radii, "fill": fill}}
save("d2", [TILE,
    panel_rect("Window", [120, 240, 720, 580], 48, "#2E3C43"),
    panel_rect("TitleStrip", [120, 240, 720, 80], [48, 48, 0, 0], "#4A5B64"),
    panel_rect("Gutter", [120, 320, 100, 500], [0, 0, 0, 48], "#222D33")]
    + lines(250, 360, 110, [260, 380, 300, 420, 240], [0, 1, 1, 2, 0], COLORS, h=46)
    + [HALO] + FEATHER)

# E1/E2: code screen below the feather.
def feather_at(deg, cx, cy, scale, y1, w0=40, w1=60, halo=False):
    out = [fill_path("Vane", vane(deg, cx, cy, scale), "#009688"),
           fill_path("Shaft", shaft(deg, cx, cy, scale, y1=y1, w0=w0, w1=w1), "#80CBC4")]
    if halo:
        out.insert(0, {"cmd": "shape.create", "params": {"kind": "path", "name": "FeatherHalo",
            "path": {"subpaths": [vane(deg, cx, cy, scale)["subpaths"][0]], "fillRule": "nonzero"},
            "fill": "#0F111A", "stroke": {"width": 40, "color": "#0F111A", "opacity": 90, "align": "outside", "join": "round"}}})
    return out

def screen(x, y, w, h, strip, gutter):
    return [panel_rect("Window", [x, y, w, h], 48, "#2E3C43"),
            panel_rect("TitleStrip", [x, y, w, strip], [48, 48, 0, 0], "#4A5B64"),
            panel_rect("Gutter", [x, y + strip, gutter, h - strip], [0, 0, 0, 48], "#222D33")]

save("e1", [TILE] + screen(130, 570, 764, 300, 64, 90)
     + lines(250, 662, 70, [300, 420, 340], [0, 1, 1], COLORS, h=40)
     + feather_at(45, 560, 340, 0.6, 520, w0=44, w1=64))

save("e2", [TILE] + screen(120, 380, 784, 500, 80, 100)
     + lines(250, 490, 75, [380, 460, 400, 310], [0, 1, 1, 0], COLORS, h=46)
     + feather_at(30, 752, 404, 0.8, 480, halo=True))
