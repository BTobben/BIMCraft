"""Export sheet-list definitions, placed views and family formulas from a Revit project."""
import hashlib
import json
import os

import clr
clr.AddReference('RevitAPI')
clr.AddReference('RevitServices')

from Autodesk.Revit.DB import (BuiltInCategory, BuiltInParameter, Family, FilteredElementCollector, ScheduleFilterType,
    ScheduleSheetInstance, ScheduleSortOrder, SectionType, StorageType, View, View3D, ViewPlacementOnSheetStatus, ViewSchedule, ViewSheet)
from RevitServices.Persistence import DocumentManager


def identity(e):
    try:
        name = e.Name
    except Exception:
        name = e.get_Parameter(BuiltInParameter.SYMBOL_NAME_PARAM).AsString()
    return {'id': int(e.Id.Value), 'uid': e.UniqueId, 'name': name}


def xy(p):
    return [p.X * 304.8, p.Y * 304.8]


def parameter(p):
    if not p.HasValue:
        return None
    if p.StorageType == StorageType.String:
        return p.AsString()
    if p.StorageType == StorageType.Integer:
        return p.AsInteger()
    if p.StorageType == StorageType.Double:
        return p.AsDouble()
    if p.StorageType == StorageType.ElementId:
        return int(p.AsElementId().Value)
    return None


def schedule(view):
    definition = view.Definition
    result = identity(view)
    result.update(category=int(definition.CategoryId.Value), fields=[], filters=[], sorting=[], instances=[],
                  grouped=not definition.IsItemized, totals=definition.ShowGrandTotal,
                  showTitle=definition.ShowTitle, showHeaders=definition.ShowHeaders)
    for key in definition.GetFieldOrder():
        field = definition.GetField(key)
        result['fields'].append(dict(id=int(key.IntegerValue), parameter=int(field.ParameterId.Value),
            name=field.GetName(), heading=field.ColumnHeading, hidden=field.IsHidden,
            width=field.SheetColumnWidth * 304.8, calculated=field.IsCalculatedField))
    for f in definition.GetFilters():
        if f.IsStringValue:
            value = f.GetStringValue()
        elif f.IsIntegerValue:
            value = f.GetIntegerValue()
        elif f.IsDoubleValue:
            value = f.GetDoubleValue()
        elif f.IsElementIdValue:
            value = int(f.GetElementIdValue().Value)
        else:
            value = None
        operations = ['Equal', 'NotEqual', 'GreaterThan', 'GreaterThanOrEqual', 'LessThan', 'LessThanOrEqual',
                      'Contains', 'NotContains', 'BeginsWith', 'NotBeginsWith', 'EndsWith', 'NotEndsWith',
                      'HasValue', 'HasNoValue', 'HasParameter']
        op = next((name for name in operations if f.FilterType == getattr(ScheduleFilterType, name, None)), None)
        result['filters'].append(dict(field=int(f.FieldId.IntegerValue), op=op, value=value))
    for order in definition.GetSortGroupFields():
        result['sorting'].append(dict(field=int(order.FieldId.IntegerValue),
            descending=order.SortOrder == ScheduleSortOrder.Descending, header=order.ShowHeader,
            footer=order.ShowFooter, blank=order.ShowBlankLine))
    body = view.GetTableData().GetSectionData(SectionType.Body)
    result['rows'] = [[view.GetCellText(SectionType.Body, r, c)
                      for c in range(body.FirstColumnNumber, body.LastColumnNumber + 1)]
                      for r in range(body.FirstRowNumber, body.LastRowNumber + 1)]
    result['rowHeights'] = [body.GetRowHeight(r) * 304.8 for r in range(body.FirstRowNumber, body.LastRowNumber + 1)]
    heights = view.GetScheduleHeightsOnSheet()
    result['paper'] = dict(title=heights.TitleHeight * 304.8, header=heights.ColumnHeaderHeight * 304.8,
                           rows=[h * 304.8 for h in heights.GetBodyRowHeights()])
    return result


def write(path, result):
    with open(path + '.part', 'w', encoding='utf-8') as stream:
        json.dump(result, stream, ensure_ascii=False, allow_nan=False)
    os.replace(path + '.part', path)


def export(source, output, read_families=True):
    doc = DocumentManager.Instance.CurrentDBDocument
    title = os.path.splitext(os.path.basename(source))[0].casefold()
    if doc is None or os.path.splitext(doc.Title)[0].casefold() not in (title, title + '_detached'):
        raise ValueError('Open the source RVT or an identical detached working copy.')
    digest = hashlib.sha256()
    with open(source, 'rb') as stream:
        for data in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(data)
    result = dict(sourceSha256=digest.hexdigest(), schedules=[], sheets=[], views=[], families=[], errors=[])
    result['numberParameter'] = int(BuiltInParameter.SHEET_NUMBER)
    result['nameParameter'] = int(BuiltInParameter.SHEET_NAME)
    sheet_category = int(BuiltInCategory.OST_Sheets)
    schedule_ids = {}
    for view in FilteredElementCollector(doc).OfClass(ViewSchedule):
        if not view.IsTemplate and int(view.Definition.CategoryId.Value) == sheet_category:
            try:
                data = schedule(view)
                result['schedules'].append(data)
                schedule_ids[data['id']] = data
            except Exception as error:
                result['errors'].append(['schedule', int(view.Id.Value), str(error)])
    wanted = {f['parameter'] for v in schedule_ids.values() for f in v['fields']}
    for sheet in FilteredElementCollector(doc).OfClass(ViewSheet):
        item = identity(sheet)
        item.update(number=sheet.SheetNumber, placeholder=sheet.IsPlaceholder,
                    values={str(p.Id.Value): parameter(p) for p in sheet.Parameters if int(p.Id.Value) in wanted})
        result['sheets'].append(item)
    for instance in FilteredElementCollector(doc).OfClass(ScheduleSheetInstance):
        item = schedule_ids.get(int(instance.ScheduleId.Value))
        if item is None or instance.IsTitleblockRevisionSchedule:
            continue
        sheet = doc.GetElement(instance.OwnerViewId)
        box = instance.get_BoundingBox(sheet)
        if box is None:
            continue
        data = identity(instance)
        data.update(sheet=int(sheet.Id.Value), bounds=[xy(box.Min), xy(box.Max)], segment=instance.SegmentIndex)
        item['instances'].append(data)
    for view in FilteredElementCollector(doc).OfClass(View):
        if not view.IsTemplate:
            try:
                item = identity(view)
                item.update(kind=int(view.ViewType), apiType=view.GetType().Name, printable=view.CanBePrinted,
                            placed=isinstance(view, ViewSheet) or view.GetPlacementOnSheetStatus() != ViewPlacementOnSheetStatus.NotPlaced)
                if isinstance(view, View3D):
                    orientation = view.GetOrientation()
                    d = orientation.ForwardDirection
                    item['camera'] = dict(perspective=view.IsPerspective, forward=[d.X,d.Y,d.Z],
                                          activeSectionBox=view.IsSectionBoxActive)
                result['views'].append(item)
            except Exception as error:
                result['errors'].append(['view', int(view.Id.Value), str(error)])
    write(output, result)
    if read_families:
        categories = {int(x) for x in (BuiltInCategory.OST_Furniture, BuiltInCategory.OST_DetailComponents, BuiltInCategory.OST_GenericAnnotation)}
        for family in FilteredElementCollector(doc).OfClass(Family):
            if not family.IsEditable or family.FamilyCategory is None or int(family.FamilyCategory.Id.Value) not in categories:
                continue
            project = None
            try:
                project = doc.EditFamily(family)
                item = identity(family)
                item['types'] = [identity(doc.GetElement(key)) for key in family.GetFamilySymbolIds()]
                item['formulas'] = []
                for p in project.FamilyManager.Parameters:
                    try:
                        if p.Formula:
                            item['formulas'].append(dict(name=p.Definition.Name, formula=p.Formula, instance=p.IsInstance,
                                                         spec=p.Definition.GetDataType().TypeId))
                    except Exception as error:
                        result['errors'].append(['family-parameter', int(family.Id.Value), str(error)])
                result['families'].append(item)
            except Exception as error:
                result['errors'].append(['family', int(family.Id.Value), str(error)])
            finally:
                if project is not None:
                    project.Close(False)
        write(output, result)
    return output


OUT = export(str(IN[0]), str(IN[1]), bool(IN[2]) if len(IN) > 2 else True)
