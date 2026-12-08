"""Extract paper ink from a Revit sheet reference with PDF enabled. Requires pdfplumber."""
import argparse
import json
import math
from collections import Counter
from pathlib import Path

import pdfplumber
from PIL import Image, ImageChops

MM = 25.4 / 72


def extent(points):
    x, y = zip(*points)
    return [min(x), min(y), max(x), max(y)]


def inside(a, b, tolerance=0.25):
    return (a[0] >= b[0] - tolerance and a[1] >= b[1] - tolerance
            and a[2] <= b[2] + tolerance and a[3] <= b[3] + tolerance)


def rect(value):
    a, b = value
    return [a[0], a[1], b[0], b[1]]


def rgb(value):
    if isinstance(value, (int, float)):
        value = (value,) * 3
    if value and len(value) == 4:
        c, m, y, k = value
        value = tuple((1 - v) * (1 - k) for v in (c, m, y))
    return [round(255 * min(1, max(0, v))) for v in value] if value and len(value) == 3 else None


def bezier(a, b, c, d, points, depth=0):
    def middle(x, y):
        return tuple((u + v) * 0.5 for u, v in zip(x, y))

    chord = math.dist(a, d)
    length = math.dist(a, b) + math.dist(b, c) + math.dist(c, d)
    if length - chord <= 0.01 or depth == 10:
        points.append(d)
        return
    ab, bc, cd = middle(a, b), middle(b, c), middle(c, d)
    e, f = middle(ab, bc), middle(bc, cd)
    mid = middle(e, f)
    bezier(a, ab, e, mid, points, depth + 1)
    bezier(mid, f, cd, d, points, depth + 1)


def drawing(page, point):
    for obj in [*page.lines, *page.rects, *page.curves]:
        rings, current = [], []
        for op, *args in obj.get("path", ()):
            args = [point(*p) for p in args]
            if op == "m":
                if len(current) > 1:
                    rings.append(current)
                current = args
            elif op == "l" and current:
                current += args
            elif op == "c" and current and len(args) == 3:
                bezier(current[-1], *args, current)
            elif op == "v" and current and len(args) == 2:
                bezier(current[-1], current[-1], *args, current)
            elif op == "y" and current and len(args) == 2:
                bezier(current[-1], *args, args[-1], current)
            elif op == "h" and current:
                current.append(current[0])
        if len(current) > 1:
            rings.append(current)
        if not rings:
            continue
        rings = [[tuple(round(v, 4) for v in p) for p in path] for path in rings]
        box = extent([p for ring in rings for p in ring])
        if obj["fill"]:
            color = rgb(obj["non_stroking_color"])
            polygons = [r for r in rings if len(set(r)) >= 3]
            if polygons and color != [255, 255, 255]:
                yield box, "fills", dict(rings=polygons, color=color)
        if obj["stroke"]:
            color = rgb(obj["stroking_color"])
            for path in rings:
                if len(set(path)) < 2:
                    continue
                closed = path[0] == path[-1]
                yield extent(path), "lines", dict(points=path[:-1] if closed else path, closed=closed,
                    width=(obj.get("linewidth") or 0) * MM, color=color)


def lettering(page, point):
    # Keep words of a field together while preserving deliberate gaps between labels and values.
    words = page.extract_words(return_chars=True, x_tolerance=1, y_tolerance=1)
    row = []
    for word in words + [None]:
        chars = word["chars"] if word else []
        if row and (not chars or chars[0]["x0"] - row[-1]["x1"] > 8
                    or chars[0]["x0"] < row[-1]["x0"]
                    or abs(chars[0]["bottom"] - row[-1]["bottom"]) > 1
                    or chars[0]["upright"] != row[-1]["upright"]):
            char = row[0]
            if char["upright"]:
                baseline = page.bbox[3] - char["matrix"][5]
                at = point(char["x0"], baseline)
                box = extent([point(c["x0"], c["top"]) for c in row] + [point(c["x1"], c["bottom"]) for c in row])
                text = "".join(c["text"] for c in row).strip()
                if text:
                    yield box, dict(at=at, text=text, size=max(0.5, min(100, char["size"] * MM * 0.72)),
                                    color=rgb(char["non_stroking_color"]))
            row = []
        if chars:
            if row:
                row.append({**row[-1], "text": " "})
            row.extend(chars)


def align_legend(legend, viewport):
    a, b = rect(legend["outline"]), rect(viewport["bounds"])
    return ((b[0] + b[2] - a[0] - a[2]) / 2, (b[1] + b[3] - a[1] - a[3]) / 2)


def recover_symbols(legend, viewport, drawing_items):
    dx, dy = align_legend(legend, viewport)
    for symbol in legend["symbols"]:
        if symbol.get("paths") or symbol.get("graphics") or not symbol.get("bounds"):
            continue
        a = rect(symbol["bounds"])
        box = [a[0] + dx, a[1] + dy, a[2] + dx, a[3] + dy]
        graphics = {"lines": [], "fills": []}
        for bounds, kind, obj in drawing_items:
            if inside(bounds, box, 0.6):
                convert = lambda p: [round(p[0] - dx, 3), round(p[1] - dy, 3)]
                item = {**obj, "points": list(map(convert, obj["points"]))} if kind == "lines" else {
                    **obj, "rings": [list(map(convert, ring)) for ring in obj["rings"]]}
                graphics[kind].append(item)
        if graphics["lines"] or graphics["fills"]:
            symbol["graphics"] = graphics


def register(page, png, outline):
    a, b, c, d = outline
    width, height = c-a, d-b
    pw, ph = page.width * MM, page.height * MM
    if max(abs(width-pw), abs(height-ph)) <= 2.5:
        return outline
    if not png or pw > width or ph > height:
        return None
    # A Revit PDF may be cropped to its ink. Register that crop against the independently exported full paper.
    scale = 2
    binary = lambda im: im.convert("L").point(lambda x: 255 if x < 128 else 0, "1")
    with Image.open(png) as picture:
        whole = binary(picture.resize((round(width*scale), round(height*scale))))
    ink = binary(page.to_image(resolution=51).original.resize((round(pw*scale), round(ph*scale))))
    best = (-1, 0, 0)
    for y in range(whole.height-ink.height+1):
        for x in range(whole.width-ink.width+1):
            tile = whole.crop((x, y, x+ink.width, y+ink.height))
            score = ImageChops.logical_and(ink, tile).histogram()[255]
            best = max(best, (score, x, y))
    count, x, y = best
    if count < ink.histogram()[255] * 0.6:
        return None
    return [a+x/scale, d-y/scale-ph, a+x/scale+pw, d-y/scale]


def paper(folder, source, legends):
    with pdfplumber.open(folder / source["pdf"]) as document:
        if len(document.pages) != 1:
            return None
        page = document.pages[0]
        sheet_box = rect(source["outline"])
        registered = register(page, folder/source["image"] if source.get("image") else None, sheet_box)
        if registered is None:
            return None
        x0, y0, x1, y1 = registered
        left, top, right, bottom = page.bbox
        point = lambda x, y: (x0 + (x-left) * (x1-x0) / page.width, y1 - (y-top) * (y1-y0) / page.height)
        objects = list(drawing(page, point))
        viewport_boxes = []
        for viewport in source["viewports"]:
            legend = legends.get(viewport["view"]["id"])
            is_legend = legend and viewport["rotation"] == 0 and viewport["scale"] == 1
            if is_legend or viewport.get("modelView"):
                viewport_boxes.append(rect(viewport["bounds"]))
            if viewport.get("modelView") and viewport.get("labelBounds"):
                viewport_boxes.append(rect(viewport["labelBounds"]))
            if is_legend:
                recover_symbols(legend, viewport, objects)
        outside = lambda b: inside(b, sheet_box, 2.0) and not any(inside(b, other) for other in viewport_boxes)
        graphics = {"lines": [], "fills": [], "texts": [], "logos": []}
        for box, kind, obj in objects:
            if outside(box):
                graphics[kind].append(obj)
        graphics["texts"] = [
            text for box, text in lettering(page, point)
            if outside(box) and not any(inside([*text["at"], *text["at"]], view) for view in viewport_boxes)
        ]
        tiles = Counter(image["srcsize"] for image in page.images)
        for i, image in enumerate(page.images):
            # Revit tiles the raster contribution of shaded model views across larger sheets.
            if tiles[image["srcsize"]] > 8 and len(viewport_boxes) > 0:
                continue
            crop = (max(left, image["x0"]), max(top, image["top"]), min(right, image["x1"]), min(bottom, image["bottom"]))
            if crop[0] >= crop[2] or crop[1] >= crop[3]:
                continue
            box = extent([point(*crop[:2]), point(*crop[2:])])
            if not outside(box):
                continue
            if box[2]-box[0] > 400 or box[3]-box[1] > 400:
                return None
            filename = f'paper-vectors/logo-{source["id"]}-{i}.png'
            page.crop(crop).to_image(resolution=200).original.save(folder / filename)
            graphics["logos"].append(dict(file=filename, bounds=[[box[0], box[1]], [box[2], box[3]]]))
        return graphics if any(graphics.values()) else None


def remaining_symbols(folder, legend):
    changed = [s for s in legend["symbols"] if s.get("graphics")]
    if not changed or not legend.get("symbolImage"):
        return
    pending = [s for s in legend["symbols"] if not s.get("graphics") and not s.get("paths") and s.get("bounds")]
    if not pending:
        legend["symbolImage"] = None
        return
    [a, b, c, d] = rect(legend["outline"])
    with Image.open(folder / legend["symbolImage"]) as source:
        image = Image.new("RGB", source.size, "white")
        for symbol in pending:
            [x0, y0, x1, y1] = rect(symbol["bounds"])
            pixel_x = lambda x: (x-a)*source.width/(c-a)
            pixel_y = lambda y: (d-y)*source.height/(d-b)
            box = (math.floor(pixel_x(x0))-1, math.floor(pixel_y(y1))-1,
                   math.ceil(pixel_x(x1))+1, math.ceil(pixel_y(y0))+1)
            image.paste(source.crop(box), box)
        legend["symbolImage"] = f'paper-vectors/symbols-{legend["id"]}.png'
        image.save(folder / legend["symbolImage"])


def convert(manifest):
    folder = manifest.parent
    data = json.loads(manifest.read_text(encoding="utf-8"))
    legends = {v["id"]: v for v in data["legends"]}
    for sheet in data["sheets"]:
        sheet["labelValues"] = {k: v for k,v in sheet.get("labelValues", {}).items() if len(v) <= 1024 and "\n" not in v and "\r" not in v}
        if sheet.get("pdf"):
            graphics = paper(folder, sheet, legends)
            if graphics:
                sheet["paperGraphics"] = graphics
    for legend in legends.values():
        remaining_symbols(folder, legend)
    return data


if __name__ == "__main__":
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("manifest", type=Path)
    options = args.parse_args()
    data = convert(options.manifest)
    out = options.manifest.with_name("sheets-vectors.json")
    out.write_text(json.dumps(data, ensure_ascii=False, allow_nan=False), encoding="utf-8")
    print(f'{sum("paperGraphics" in s for s in data["sheets"])} vector sheets, '
          f'{sum("graphics" in a for v in data["legends"] for a in v["symbols"])} vector symbols')
