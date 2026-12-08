"""Export Revit file references and the active model's link placements for BIMCraft."""

import hashlib
import json
import os

import clr
clr.AddReference('RevitAPI')
clr.AddReference('RevitServices')

from Autodesk.Revit.DB import (BasicFileInfo, Element, FilteredElementCollector, ModelPathUtils,
    RevitLinkInstance, RevitLinkType, TransmissionData)
from RevitServices.Persistence import DocumentManager

ELEMENT_NAME = clr.GetClrType(Element).GetProperty('Name')


def visible(path):
    return ModelPathUtils.ConvertModelPathToUserVisiblePath(path) if path is not None else None


def reference(ref):
    return dict(path=visible(ref.GetPath()), absolutePath=visible(ref.GetAbsolutePath()),
                pathType=str(ref.PathType), referenceType=str(ref.ExternalFileReferenceType),
                status=str(ref.GetLinkedFileStatus()))


def version(v):
    return dict(guid=str(v.VersionGUID), saves=int(v.NumberOfSaves))


def file_metadata(path):
    item = {'file': os.path.basename(path)}
    try:
        info = BasicFileInfo.Extract(path)
        try:
            item.update(central=info.CentralPath, workshared=info.IsWorkshared, version=version(info.GetDocumentVersion()))
        finally:
            info.Dispose()
        model_path = ModelPathUtils.ConvertUserVisiblePathToModelPath(path)
        data = TransmissionData.ReadTransmissionData(model_path)
        item['references'] = [] if data is None else [dict(reference(data.GetLastSavedReferenceData(eid)), id=int(eid.Value))
                                                       for eid in data.GetAllExternalFileReferenceIds()]
    except Exception as error:
        item['error'] = str(error)
    return item


def xyz(v, unit=1.0):
    return [v.X * unit, v.Y * unit, v.Z * unit]


def transform(t):
    return dict(origin=xyz(t.Origin, 304.8), x=xyz(t.BasisX), y=xyz(t.BasisY), z=xyz(t.BasisZ))


def export(source, directory, output):
    doc = DocumentManager.Instance.CurrentDBDocument
    title = os.path.splitext(os.path.basename(source))[0].casefold()
    if doc is None or os.path.splitext(doc.Title)[0].casefold() not in (title, title + '_detached'):
        raise ValueError('Open the source RVT or an identical detached working copy.')
    digest = hashlib.sha256()
    with open(source, 'rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    files = [file_metadata(os.path.join(directory, name)) for name in sorted(os.listdir(directory))
             if os.path.splitext(name)[1].casefold() == '.rvt']
    types = []
    for link in FilteredElementCollector(doc).OfClass(RevitLinkType):
        item = dict(id=int(link.Id.Value), uid=link.UniqueId, name=ELEMENT_NAME.GetValue(link), nested=link.IsNestedLink,
                    attachment=str(link.AttachmentType), status=str(link.GetLinkedFileStatus()))
        if link.IsExternalFileReference():
            try:
                item['reference'] = reference(link.GetExternalFileReference())
            except Exception as error:
                item['referenceError'] = str(error)
        item['resourcePaths'] = [entry.Value.InSessionPath for entry in link.GetExternalResourceReferences()]
        types.append(item)
    instances = []
    for link in FilteredElementCollector(doc).OfClass(RevitLinkInstance):
        item = dict(id=int(link.Id.Value), uid=link.UniqueId, name=link.Name, type=int(link.GetTypeId().Value),
                    transform=transform(link.GetTransform()), totalTransform=transform(link.GetTotalTransform()))
        child = link.GetLinkDocument()
        if child is not None:
            item.update(loadedPath=child.PathName, loadedVersion=version(child.GetDocumentVersion()))
        instances.append(item)
    with open(output + '.part', 'w', encoding='utf-8') as stream:
        json.dump(dict(sourceSha256=digest.hexdigest(), files=files, types=types, instances=instances), stream,
                  ensure_ascii=False, allow_nan=False, indent=2)
    os.replace(output + '.part', output)
    return output


OUT = export(str(IN[0]), str(IN[1]), str(IN[2]))
