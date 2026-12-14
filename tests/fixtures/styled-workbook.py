#!/usr/bin/env python3
"""Writes tests/fixtures/styled-workbook.xlsx: a small invented workbook (no real data) carrying what the
.xlsx preview reads besides values — column widths, row heights, fills, fonts, borders, alignment, wrap,
built-in and custom number formats (currency, thousands, negatives in red and brackets, percent),
a merged title, a hidden column and a second sheet. Run: python3 -I tests/fixtures/styled-workbook.py"""
import os
import zipfile
from xml.sax.saxutils import escape

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "styled-workbook.xlsx")

CONTENT_TYPES = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
<Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>
</Types>"""

ROOT_RELS = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"""

# The sheets are listed out of part order on purpose: the preview must follow the relationship, not the number.
WORKBOOK = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<sheets>
<sheet name="Invoices &amp; totals" sheetId="1" r:id="rId7"/>
<sheet name="Notes" sheetId="2" r:id="rId3"/>
</sheets>
</workbook>"""

WORKBOOK_RELS = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
<Relationship Id="rId7" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="/xl/worksheets/sheet1.xml"/>
<Relationship Id="rId8" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
<Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>
</Relationships>"""

# cellXfs (the cell's s attribute):
#  0 default            1 header: navy fill, white bold, centred, wrapped, thin borders
#  2 £#,##0.00 + borders 3 #,##0.00;[Red](#,##0.00)    4 0.0%     5 yyyy-mm-dd
#  6 title: bold 16pt    7 italic grey text, wrapped, top   8 builtin 4 (#,##0.00) bold, top border medium
#  9 "€"#,##0.00 with red negatives                       10 [$$-409]#,##0.00   11 yellow fill, empty
STYLES = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<numFmts count="6">
<numFmt numFmtId="164" formatCode="&quot;£&quot;#,##0.00"/>
<numFmt numFmtId="165" formatCode="#,##0.00;[Red]\\(#,##0.00\\)"/>
<numFmt numFmtId="166" formatCode="0.0%"/>
<numFmt numFmtId="167" formatCode="yyyy\\-mm\\-dd"/>
<numFmt numFmtId="168" formatCode="[$€-407]#,##0.00;[Red]\\-[$€-407]#,##0.00"/>
<numFmt numFmtId="169" formatCode="[$$-409]#,##0.00"/>
</numFmts>
<fonts count="5">
<font><sz val="11"/><color theme="1"/><name val="Calibri"/><family val="2"/></font>
<font><b/><sz val="11"/><color rgb="FFFFFFFF"/><name val="Calibri"/><family val="2"/></font>
<font><b/><sz val="16"/><color rgb="FF1F3864"/><name val="Calibri"/><family val="2"/></font>
<font><i/><sz val="10"/><color rgb="FF7F7F7F"/><name val="Calibri"/><family val="2"/></font>
<font><b/><sz val="11"/><color theme="1"/><name val="Calibri"/><family val="2"/></font>
</fonts>
<fills count="4">
<fill><patternFill patternType="none"/></fill>
<fill><patternFill patternType="gray125"/></fill>
<fill><patternFill patternType="solid"><fgColor rgb="FF1F4E79"/><bgColor indexed="64"/></patternFill></fill>
<fill><patternFill patternType="solid"><fgColor rgb="FFFFF2CC"/><bgColor indexed="64"/></patternFill></fill>
</fills>
<borders count="3">
<border><left/><right/><top/><bottom/><diagonal/></border>
<border><left style="thin"><color rgb="FFBFBFBF"/></left><right style="thin"><color rgb="FFBFBFBF"/></right><top style="thin"><color rgb="FFBFBFBF"/></top><bottom style="thin"><color rgb="FFBFBFBF"/></bottom><diagonal/></border>
<border><left/><right/><top style="medium"><color rgb="FF000000"/></top><bottom style="double"><color rgb="FF000000"/></bottom><diagonal/></border>
</borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
<cellXfs count="12">
<xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
<xf numFmtId="0" fontId="1" fillId="2" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1" applyAlignment="1"><alignment horizontal="center" vertical="center" wrapText="1"/></xf>
<xf numFmtId="164" fontId="0" fillId="0" borderId="1" xfId="0" applyNumberFormat="1" applyBorder="1"/>
<xf numFmtId="165" fontId="0" fillId="0" borderId="1" xfId="0" applyNumberFormat="1" applyBorder="1"/>
<xf numFmtId="166" fontId="0" fillId="0" borderId="1" xfId="0" applyNumberFormat="1" applyBorder="1"/>
<xf numFmtId="167" fontId="0" fillId="0" borderId="1" xfId="0" applyNumberFormat="1" applyBorder="1"/>
<xf numFmtId="0" fontId="2" fillId="0" borderId="0" xfId="0" applyFont="1"/>
<xf numFmtId="0" fontId="3" fillId="0" borderId="0" xfId="0" applyFont="1" applyAlignment="1"><alignment vertical="top" wrapText="1"/></xf>
<xf numFmtId="4" fontId="4" fillId="0" borderId="2" xfId="0" applyNumberFormat="1" applyFont="1" applyBorder="1"/>
<xf numFmtId="168" fontId="0" fillId="0" borderId="1" xfId="0" applyNumberFormat="1" applyBorder="1"/>
<xf numFmtId="169" fontId="0" fillId="0" borderId="1" xfId="0" applyNumberFormat="1" applyBorder="1"/>
<xf numFmtId="0" fontId="0" fillId="3" borderId="1" xfId="0" applyFill="1" applyBorder="1"/>
</cellXfs>
</styleSheet>"""

strings = []


def s(text):
    if text not in strings:
        strings.append(text)
    return strings.index(text)


def col(i):
    out = ""
    i += 1
    while i:
        i, r = divmod(i - 1, 26)
        out = chr(65 + r) + out
    return out


def cell(ref, value, style=0):
    st = f' s="{style}"' if style else ""
    if value is None:
        return f'<c r="{ref}"{st}/>'
    if isinstance(value, str):
        return f'<c r="{ref}"{st} t="s"><v>{s(value)}</v></c>'
    return f'<c r="{ref}"{st}><v>{value}</v></c>'


HEADERS = ["Invoice No.", "Issue Date", "Customer", "Net (GBP)", "Adjustment", "VAT rate", "Total EUR", "Total USD", "Hidden"]
CUSTOMERS = ["Acme Widgets Ltd", "Blue Harbour Trading", "Cobalt & Finch Studio", "Delta Orchard Co-operative"]
rows_xml = []
# Row 1: a title merged across A1:E1, 28pt tall.
rows_xml.append('<row r="1" ht="28" customHeight="1">' + cell("A1", "Quarterly invoice summary (sample data)", 6) + "</row>")
# Row 2: headers, 36pt tall so the wrapped header text fits on two lines.
rows_xml.append('<row r="2" ht="36" customHeight="1">' + "".join(cell(f"{col(i)}2", h, 1) for i, h in enumerate(HEADERS)) + "</row>")
for n in range(12):
    r = n + 3
    net = round(1234.5 + n * 87.25 - (n % 3) * 640.4, 2)
    adj = round((-1) ** n * (n * 12.345), 3)
    serial = 46239 + n * 7  # 2026-08-05 onwards
    cells = [
        cell(f"A{r}", f"INV-{1001 + n}"),
        cell(f"B{r}", serial, 5),
        cell(f"C{r}", CUSTOMERS[n % 4]),
        cell(f"D{r}", net, 2),
        cell(f"E{r}", adj, 3),
        cell(f"F{r}", 0.2 if n % 4 else 0.05, 4),
        cell(f"G{r}", round(-net * 1.17 if n == 4 else net * 1.17, 2), 9),
        cell(f"H{r}", round(net * 1.27, 2), 10),
        cell(f"I{r}", "secret column"),
    ]
    rows_xml.append(f'<row r="{r}">' + "".join(cells) + "</row>")
# Row 15: totals with a medium top and double bottom border, built-in format 4, and an empty yellow cell.
total = round(sum(round(1234.5 + n * 87.25 - (n % 3) * 640.4, 2) for n in range(12)), 2)
rows_xml.append('<row r="15">' + cell("C15", "Total") + f'<c r="D15" s="8"><f>SUM(D3:D14)</f><v>{total}</v></c>' + cell("E15", None, 11) + "</row>")
# Row 17: a long note that wraps inside a merged C17:F18 block, top aligned.
rows_xml.append('<row r="17">' + cell("C17", "Notes: amounts are invented for this fixture. Negative adjustments show in red brackets; totals use the built-in #,##0.00 format.", 7) + "</row>")
rows_xml.append('<row r="19">' + cell("A19", "End of sample") + "</row>")

SHEET1 = f"""<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<sheetViews><sheetView workbookViewId="0"/></sheetViews>
<sheetFormatPr defaultRowHeight="15"/>
<cols>
<col min="1" max="1" width="12.7109375" customWidth="1"/>
<col min="2" max="2" width="11.42578125" customWidth="1"/>
<col min="3" max="3" width="28" customWidth="1"/>
<col min="4" max="5" width="13.5703125" customWidth="1"/>
<col min="6" max="6" width="9.140625" customWidth="1"/>
<col min="7" max="8" width="14" customWidth="1"/>
<col min="9" max="9" width="20" hidden="1" customWidth="1"/>
</cols>
<sheetData>
{''.join(rows_xml)}
</sheetData>
<mergeCells count="2"><mergeCell ref="A1:E1"/><mergeCell ref="C17:F18"/></mergeCells>
</worksheet>"""

SHEET2 = f"""<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<sheetViews><sheetView showGridLines="0" workbookViewId="0"/></sheetViews>
<sheetData>
<row r="1">{cell("A1", "Plain second sheet")}{cell("B1", 3.14159)}</row>
</sheetData>
</worksheet>"""


def shared_strings():
    items = "".join(f'<si><t xml:space="preserve">{escape(t)}</t></si>' for t in strings)
    return f"""<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="{len(strings)}" uniqueCount="{len(strings)}">{items}</sst>"""


with zipfile.ZipFile(OUT, "w", zipfile.ZIP_DEFLATED) as z:
    for name, data in [
        ("[Content_Types].xml", CONTENT_TYPES),
        ("_rels/.rels", ROOT_RELS),
        ("xl/workbook.xml", WORKBOOK),
        ("xl/_rels/workbook.xml.rels", WORKBOOK_RELS),
        ("xl/styles.xml", STYLES),
        ("xl/worksheets/sheet1.xml", SHEET1),
        ("xl/worksheets/sheet2.xml", SHEET2),
        ("xl/sharedStrings.xml", shared_strings()),
    ]:
        info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
        info.compress_type = zipfile.ZIP_DEFLATED
        z.writestr(info, data)
print(OUT)
