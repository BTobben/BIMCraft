"""Export sheet references and editable legend annotations in a Dynamo CPython 3 node."""
import hashlib
import json
import os
import math

import clr
clr.AddReference('RevitAPI')
clr.AddReference('RevitServices')
clr.AddReference('System.Drawing')

from Autodesk.Revit.DB import (BuiltInCategory, BuiltInParameter, Curve, ElementId, ExportRange, FamilyInstance,
    FilteredElementCollector, FitDirectionType, GeometryInstance, ImageExportOptions, ImageFileType,
    ImageResolution, Level, Options, PDFExportOptions, PlanViewPlane, PolyLine, TextNote, View, ViewPlan, ViewSheet, ViewType, XYZ, ZoomFitType)
from RevitServices.Persistence import DocumentManager
from System.Collections.Generic import List
from System.Drawing import Bitmap, Color, Graphics, GraphicsUnit, Rectangle
from System.Drawing.Imaging import ImageFormat


def xyz(p):
    return [p.X * 304.8, p.Y * 304.8, p.Z * 304.8]


def uv(p):
    return [p.U * 304.8, p.V * 304.8]


def model_view(view):
    if not view.CropBoxActive:
        return None
    box = view.CropBox
    lo, hi = box.Min, box.Max
    transform = box.Transform
    if isinstance(view, ViewPlan) and view.ViewType == ViewType.FloorPlan and view.GenLevel:
        crop = view.GetCropRegionShapeManager()
        if crop.ShapeSet or crop.Split:
            return None
        result = dict(kind='FloorPlan', level=int(view.GenLevel.Id.Value),
                      crop=[xyz(transform.OfPoint(lo)), xyz(transform.OfPoint(hi))],
                      right=[view.RightDirection.X, view.RightDirection.Y], up=[view.UpDirection.X, view.UpDirection.Y])
        levels = view.GetViewRange()
        height = []
        for plane in [PlanViewPlane.TopClipPlane, PlanViewPlane.CutPlane, PlanViewPlane.BottomClipPlane, PlanViewPlane.ViewDepthPlane]:
            level = view.Document.GetElement(levels.GetLevelId(plane))
            height.append((level.ProjectElevation + levels.GetOffset(plane)) * 304.8 if isinstance(level, Level) else None)
        result['heights'] = height
        levels.Dispose()
        return result
    if view.ViewType == ViewType.Section:
        return dict(kind='Section',
                    start=xyz(transform.OfPoint(XYZ(lo.X, lo.Y, hi.Z))), end=xyz(transform.OfPoint(XYZ(hi.X, lo.Y, hi.Z))),
                    top=xyz(transform.OfPoint(XYZ(lo.X, hi.Y, hi.Z)))[2], depth=(hi.Z - lo.Z) * 304.8,
                    toward=[-view.ViewDirection.X, -view.ViewDirection.Y], up=view.UpDirection.Z)
    return None


def identity(e):
    label = try_value(lambda: e.Name, None)
    if not label:
        label = try_value(lambda: e.get_Parameter(BuiltInParameter.SYMBOL_NAME_PARAM).AsString(), e.GetType().Name)
    return {'id': int(e.Id.Value), 'uid': e.UniqueId, 'name': label}


def try_value(read, fallback=None):
    try:
        return read()
    except Exception:
        return fallback


def strokes(geometry, depth=0):
    if geometry is None or depth > 16:
        return
    for item in geometry:
        if isinstance(item, GeometryInstance):
            for path in strokes(item.GetInstanceGeometry(), depth + 1):
                yield path
        elif isinstance(item, Curve):
            yield [xyz(p) for p in item.Tessellate()]
        elif isinstance(item, PolyLine):
            yield [xyz(p) for p in item.GetCoordinates()]


def text_note(note):
    result = identity(note)
    note_type = note.Document.GetElement(note.GetTypeId())
    type_param = note_type.get_Parameter(BuiltInParameter.TEXT_SIZE)
    result.update(text=note.Text, at=xyz(note.Coord), size=type_param.AsDouble() * 304.8,
                  angle=math.degrees(math.atan2(note.BaseDirection.Y, note.BaseDirection.X)),
                  width=note.Width * 304.8, horizontal=str(note.HorizontalAlignment),
                  font=try_value(lambda: note_type.get_Parameter(BuiltInParameter.TEXT_FONT).AsString()))
    return result


def export_png(doc, view, directory, reuse):
    # Export into its own folder so its resolved name never depends on translated suffixes.
    folder = os.path.join(directory, 'view-{}'.format(view.Id.Value))
    os.makedirs(folder, exist_ok=True)
    names = [name for name in os.listdir(folder) if name.lower().endswith('.png')]
    if reuse and len(names) == 1:
        return 'view-{}/{}'.format(view.Id.Value, names[0])
    if names:
        raise ValueError('Choose an empty export directory for a new RVT revision.')
    options = ImageExportOptions()
    try:
        options.ExportRange = ExportRange.SetOfViews
        ids = List[ElementId]()
        ids.Add(view.Id)
        options.SetViewsAndSheets(ids)
        options.ZoomType = ZoomFitType.FitToPage
        options.FitDirection = FitDirectionType.Horizontal
        options.PixelSize = 2400
        options.ImageResolution = ImageResolution.DPI_150
        options.HLRandWFViewsFileType = ImageFileType.PNG
        options.ShadowViewsFileType = ImageFileType.PNG
        options.FilePath = os.path.join(folder, 'reference')
        doc.ExportImage(options)
    finally:
        options.Dispose()
    names = [name for name in os.listdir(folder) if name.lower().endswith('.png')]
    if len(names) != 1:
        raise ValueError('Expected one PNG for view {}, got {}'.format(view.Id.Value, len(names)))
    return 'view-{}/{}'.format(view.Id.Value, names[0])


def export_pdf(doc, view, directory, reuse):
    folder = os.path.join(directory, 'paper-vectors')
    os.makedirs(folder, exist_ok=True)
    stem = 'sheet-{}'.format(view.Id.Value)
    path = os.path.join(folder, stem + '.pdf')
    if not (reuse and os.path.isfile(path)):
        if os.path.exists(path):
            raise ValueError('Choose an empty export directory for a new RVT revision.')
        ids = List[ElementId]()
        ids.Add(view.Id)
        options = PDFExportOptions()
        try:
            options.Combine = True
            options.FileName = stem
            options.AlwaysUseRaster = False
            if not doc.Export(folder, ids, options) or not os.path.isfile(path):
                raise ValueError('Revit did not create ' + stem + '.pdf')
        finally:
            options.Dispose()
    return 'paper-vectors/' + stem + '.pdf'


def labels(element):
    values = {}
    for parameter in element.Parameters:
        value = try_value(lambda: parameter.AsString()) or try_value(lambda: parameter.AsValueString())
        if value:
            text = str(value).strip()
            if text and len(text) <= 1024 and '\n' not in text and '\r' not in text:
                values[str(parameter.Definition.Name)] = text
    return values


def symbol_layer(legend, directory):
    boxes = [symbol['bounds'] for symbol in legend['symbols'] if not symbol['paths'] and symbol.get('bounds')]
    if not boxes:
        return None
    [[x0, y0], [x1, y1]] = legend['outline']
    if x1 <= x0 or y1 <= y0:
        return None
    original = Bitmap(os.path.join(directory, legend['image']))
    target = Bitmap(original.Width, original.Height)
    graphics = Graphics.FromImage(target)
    try:
        graphics.Clear(Color.White)
        for lo, hi in boxes:
            left = max(0, int(math.floor((lo[0] - x0) * original.Width / (x1 - x0))) - 1)
            right = min(original.Width, int(math.ceil((hi[0] - x0) * original.Width / (x1 - x0))) + 1)
            top = max(0, int(math.floor((y1 - hi[1]) * original.Height / (y1 - y0))) - 1)
            bottom = min(original.Height, int(math.ceil((y1 - lo[1]) * original.Height / (y1 - y0))) + 1)
            if right > left and bottom > top:
                rect = Rectangle(left, top, right - left, bottom - top)
                graphics.DrawImage(original, rect, rect, GraphicsUnit.Pixel)
        name = 'symbols-{}.png'.format(legend['id'])
        target.Save(os.path.join(directory, name), ImageFormat.Png)
        return name
    finally:
        graphics.Dispose()
        target.Dispose()
        original.Dispose()


def export(source_path, destination, vector_pdf=False):
    doc = DocumentManager.Instance.CurrentDBDocument
    title = os.path.splitext(os.path.basename(source_path))[0].casefold()
    opened = os.path.splitext(doc.Title)[0].casefold() if doc is not None else ''
    if opened not in (title, title + '_detached'):
        raise ValueError('Open the source RVT or a byte-identical detached working copy.')
    digest = hashlib.sha256()
    with open(source_path, 'rb') as source:
        for data in iter(lambda: source.read(1024 * 1024), b''):
            digest.update(data)
    os.makedirs(destination, exist_ok=True)
    path = os.path.join(destination, 'sheets.json')
    source_hash = digest.hexdigest()
    reuse = False
    if os.path.isfile(path):
        with open(path, encoding='utf-8') as file:
            reuse = json.load(file)['sourceSha256'] == source_hash
        if not reuse:
            raise ValueError('Choose an empty export directory for a new RVT revision.')
    result = {'sourceSha256': source_hash, 'sheets': [], 'legends': [], 'errors': []}
    for s in FilteredElementCollector(doc).OfClass(ViewSheet):
        sheet = identity(s)
        sheet.update(number=s.SheetNumber, placeholder=s.IsPlaceholder,
                     outline=[uv(s.Outline.Min), uv(s.Outline.Max)], viewports=[], titleBlocks=[])
        for key in s.GetAllViewports():
            v = doc.GetElement(key)
            box = v.GetBoxOutline()
            vp = identity(v)
            view = doc.GetElement(v.ViewId)
            vp.update(view=identity(view), scale=view.Scale, rotation=int(v.Rotation),
                      bounds=[xyz(box.MinimumPoint), xyz(box.MaximumPoint)], center=xyz(v.GetBoxCenter()))
            native = try_value(lambda: model_view(view))
            if native:
                vp['modelView'] = native
            label = try_value(lambda: v.GetLabelOutline())
            if label is not None:
                vp['labelBounds'] = [xyz(label.MinimumPoint), xyz(label.MaximumPoint)]
            sheet['viewports'].append(vp)
        if not s.IsPlaceholder:
            if vector_pdf:
                sheet['labelValues'] = {**labels(doc.ProjectInformation), **labels(s)}
            for block in FilteredElementCollector(doc, s.Id).OfCategory(BuiltInCategory.OST_TitleBlocks).WhereElementIsNotElementType():
                item = identity(block)
                item['type'] = identity(doc.GetElement(block.GetTypeId()))
                sheet['titleBlocks'].append(item)
                if vector_pdf:
                    sheet['labelValues'].update(labels(block))
            try:
                sheet['image'] = export_png(doc, s, destination, reuse)
            except Exception as error:
                result['errors'].append([int(s.Id.Value), str(error)])
            if vector_pdf and s.CanBePrinted:
                try:
                    sheet['pdf'] = export_pdf(doc, s, destination, reuse)
                except Exception as error:
                    result['errors'].append([int(s.Id.Value), 'PDF: ' + str(error)])
        result['sheets'].append(sheet)
    for v in FilteredElementCollector(doc).OfClass(View):
        if v.IsTemplate or v.ViewType != ViewType.Legend:
            continue
        legend = identity(v)
        legend.update(scale=v.Scale, outline=[uv(v.Outline.Min), uv(v.Outline.Max)], notes=[], symbols=[])
        legend['notes'] = [text_note(n) for n in FilteredElementCollector(doc, v.Id).OfClass(TextNote) if n.OwnerViewId == v.Id]
        options = Options()
        options.View = v
        for instance in FilteredElementCollector(doc, v.Id).OfClass(FamilyInstance):
            if instance.OwnerViewId != v.Id:
                continue
            symbol = identity(instance)
            symbol['paths'] = try_value(lambda: list(strokes(instance.get_Geometry(options))), [])
            symbol['type'] = identity(instance.Symbol)
            bounds = try_value(lambda: instance.get_BoundingBox(v))
            if bounds is not None:
                symbol['bounds'] = [xyz(bounds.Min), xyz(bounds.Max)]
            legend['symbols'].append(symbol)
        options.Dispose()
        try:
            legend['image'] = export_png(doc, v, destination, reuse)
            legend['symbolImage'] = symbol_layer(legend, destination)
        except Exception as error:
            result['errors'].append([int(v.Id.Value), str(error)])
        result['legends'].append(legend)
    with open(path + '.part', 'w', encoding='utf-8') as file:
        json.dump(result, file, ensure_ascii=False, allow_nan=False)
    os.replace(path + '.part', path)
    return '{} sheets, {} legends, {} errors'.format(len(result['sheets']), len(result['legends']), len(result['errors']))


# Inputs are the source RVT path, export directory and optionally a vector PDF flag.
OUT = export(str(IN[0]), str(IN[1]), bool(IN[2]) if len(IN) > 2 else False)
