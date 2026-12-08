"""Export editable detail curves from the active model in a Dynamo CPython 3 node."""
import hashlib
import json
import os

import clr
clr.AddReference('RevitAPI')
clr.AddReference('RevitServices')

from Autodesk.Revit.DB import Arc, DetailCurve, ElementId, GraphicsStyleType, Line, ViewType
from RevitServices.Persistence import DocumentManager


def xyz(p):
    return [p.X * 304.8, p.Y * 304.8, p.Z * 304.8]


def unit(p):
    return [p.X, p.Y, p.Z]


def identity(e):
    return {'id': e.Id.Value, 'uid': e.UniqueId, 'name': e.Name}


def export(source_path, scope_path, destination):
    if not destination.lower().endswith('.json') or os.path.abspath(scope_path) == os.path.abspath(destination):
        raise ValueError('Choose a separate JSON destination.')
    doc = DocumentManager.Instance.CurrentDBDocument
    title = os.path.splitext(os.path.basename(source_path))[0].casefold()
    opened = os.path.splitext(doc.Title)[0].casefold() if doc is not None else ''
    if opened not in (title, title + '_detached'):
        raise ValueError('Open the source RVT or a byte-identical detached working copy.')
    with open(scope_path, encoding='utf-8-sig') as file:
        scope = json.load(file)
    digest = hashlib.sha256()
    with open(source_path, 'rb') as file:
        for chunk in iter(lambda: file.read(1024 * 1024), b''):
            digest.update(chunk)
    source_hash = digest.hexdigest()
    if source_hash != scope['document']['sha256'].lower():
        raise ValueError('The source RVT does not match the BIMCraft inventory.')
    data = {'sourceSha256': source_hash, 'lines': {}, 'views': {}, 'unsupported': []}
    for key, record in scope.get('curves', {}).items():
        if record['kind'] not in ('detail', 'unknown'):
            continue
        e = doc.GetElement(ElementId(int(key)))
        if not isinstance(e, DetailCurve):
            continue
        v = doc.GetElement(e.OwnerViewId)
        c = e.GeometryCurve
        s = e.LineStyle
        g = s.GraphicsStyleCategory
        pattern = g.GetLinePatternId(GraphicsStyleType.Projection).Value
        flat = (v.ViewType in (ViewType.DrawingSheet, ViewType.Legend) and v.Scale == 1
                and xyz(v.Origin) == [0, 0, 0] and unit(v.RightDirection) == [1, 0, 0]
                and unit(v.UpDirection) == [0, 1, 0])
        if isinstance(c, Line) and c.IsBound:
            curve = {'kind': 'Line', 'bounded': True, 'a': xyz(c.GetEndPoint(0)), 'b': xyz(c.GetEndPoint(1))}
        elif isinstance(c, Arc) and not c.IsBound:
            curve = {'kind': 'Arc', 'bounded': False, 'radius': c.Radius * 304.8, 'center': xyz(c.Center),
                     'x': unit(c.XDirection), 'y': unit(c.YDirection)}
        else:
            curve = None
        if not flat or curve is None or pattern != -3000010:
            data['unsupported'].append(int(key))
            continue
        item = identity(e)
        style = identity(s)
        style.update(color=[g.LineColor.Red, g.LineColor.Green, g.LineColor.Blue],
                     weight=g.GetLineWeight(GraphicsStyleType.Projection), pattern=pattern)
        item.update(curve=curve, style=style, view=v.Id.Value, plane=e.SketchPlane.Id.Value,
                    **{'class': e.GetType().Name})
        data['lines'][key] = item
        if v.Id.Value not in data['views']:
            view = identity(v)
            view.update(kind=int(v.ViewType), origin=xyz(v.Origin), right=unit(v.RightDirection),
                        up=unit(v.UpDirection), scale=v.Scale)
            data['views'][v.Id.Value] = view
    temp = destination + '.part'
    with open(temp, 'w', encoding='utf-8') as file:
        json.dump(data, file, ensure_ascii=False, allow_nan=False)
    os.replace(temp, destination)
    return '{} curves, {} unsupported'.format(len(data['lines']), len(data['unsupported']))


# Inputs are the source RVT path, the JSON from `bimcraft-cli source`, and the destination JSON path.
OUT = export(*(str(v) for v in IN[:3]))
