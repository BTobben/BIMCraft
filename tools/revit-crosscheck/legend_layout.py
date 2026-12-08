import base64, hashlib, json, os
import clr
clr.AddReference('RevitAPI')
clr.AddReference('RevitServices')
clr.AddReference('System.Drawing')
from Autodesk.Revit.DB import ElementId, ViewSheet, ImageInstance, FilteredElementCollector, BoxPlacement
from RevitServices.Persistence import DocumentManager
from System.Drawing.Imaging import ImageFormat
from System.IO import MemoryStream

# Dynamo CPython 3 inputs: source legend ElementId, original RVT release, output JSON path.
# Open the original file or a byte-identical working copy. Leave Revit's upgrade unsaved.
LEGEND_ID = int(IN[0])
SOURCE_RELEASE = int(IN[1])
OUTPUT = os.path.abspath(str(IN[2]))

def xyz(p):
    return [p.X * 304.8, p.Y * 304.8, p.Z * 304.8]

def uv(p):
    return [p.U * 304.8, p.V * 304.8]

def info(e):
    try:
        name = e.Name
    except Exception:
        name = None
    return {'id': int(e.Id.Value), 'uniqueId': e.UniqueId, 'name': name}

def box(o):
    return [xyz(o.MinimumPoint), xyz(o.MaximumPoint)]

def extract():
    doc = DocumentManager.Instance.CurrentDBDocument
    if doc is None or not os.path.isfile(doc.PathName):
        raise ValueError('Open a local RVT project before running this export.')
    source = doc.PathName
    if os.path.normcase(os.path.abspath(source)) == os.path.normcase(OUTPUT) or not OUTPUT.lower().endswith('.json'):
        raise ValueError('Choose a separate JSON destination.')
    view = doc.GetElement(ElementId(LEGEND_ID))
    if view is None or str(view.ViewType) not in ('Legend', '11'):
        raise ValueError('The designated view is not a Revit legend.')
    with open(source, 'rb') as f:
        digest_builder = hashlib.sha256()
        for chunk in iter(lambda: f.read(1024 * 1024), b''):
            digest_builder.update(chunk)
        digest = digest_builder.hexdigest()
    view_info = info(view)
    view_info.update({'scale': view.Scale, 'originMm': xyz(view.Origin),
                      'right': [view.RightDirection.X, view.RightDirection.Y, view.RightDirection.Z],
                      'up': [view.UpDirection.X, view.UpDirection.Y, view.UpDirection.Z],
                      'paperOutlineMm': [uv(view.Outline.Min), uv(view.Outline.Max)]})
    sheets = []
    for sheet in FilteredElementCollector(doc).OfClass(ViewSheet):
        for vp_id in sheet.GetAllViewports():
            vp = doc.GetElement(vp_id)
            if vp.ViewId != view.Id:
                continue
            item = info(sheet)
            item.update(number=sheet.SheetNumber, outlineMm=[uv(sheet.Outline.Min), uv(sheet.Outline.Max)],
                        viewportId=int(vp.Id.Value), viewportUniqueId=vp.UniqueId,
                        boxMm=box(vp.GetBoxOutline()), centerMm=xyz(vp.GetBoxCenter()), rotation=int(vp.Rotation))
            try:
                item['labelBoxMm'] = box(vp.GetLabelOutline())
            except Exception:
                pass
            sheets.append(item)
    rasters = []
    for element in FilteredElementCollector(doc, view.Id).OfClass(ImageInstance):
        if element.OwnerViewId != view.Id:
            continue
        item = info(element)
        symbol = doc.GetElement(element.GetTypeId())
        item.update(type=info(symbol), ownerViewId=LEGEND_ID, widthMm=element.Width * 304.8, heightMm=element.Height * 304.8,
                    cornersMm=[xyz(element.GetLocation(p)) for p in (BoxPlacement.BottomLeft, BoxPlacement.BottomRight,
                        BoxPlacement.TopRight, BoxPlacement.TopLeft)], layer=str(element.DrawLayer))
        try:
            image = symbol.GetImage()
            if image is None:
                raise ValueError('No stored bitmap')
            stream = MemoryStream()
            try:
                image.Save(stream, ImageFormat.Png)
                item['pngBase64'] = base64.b64encode(bytes(stream.ToArray())).decode('ascii')
                item['pixels'] = [image.Width, image.Height]
            finally:
                stream.Dispose()
                image.Dispose()
        except Exception as err:
            item['error'] = str(err)
        rasters.append(item)
    data = {'document': {'sourceSha256': digest, 'revitVersion': doc.Application.VersionNumber, 'sourceRelease': SOURCE_RELEASE},
            'legend': view_info, 'sheetsScanned': FilteredElementCollector(doc).OfClass(ViewSheet).GetElementCount(),
            'placements': sheets, 'images': rasters}
    out = OUTPUT
    with open(out + '.part', 'w', encoding='utf-8') as f:
        json.dump(data, f, ensure_ascii=False, indent=2, allow_nan=False)
    os.replace(out + '.part', out)
    return 'Exported {} images and {} placements across {} sheets'.format(len(rasters), len(sheets), data['sheetsScanned'])

OUT = extract()
