"""PDFs reportlab draws, for rust/fixtures/pdf_text (run by make.sh)."""
import sys
from reportlab.lib.pagesizes import A4, letter, landscape
from reportlab.pdfgen import canvas
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont

out = sys.argv[1]
pdfmetrics.registerFont(TTFont("DejaVu", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"))
pdfmetrics.registerFont(TTFont("LibSerif", "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf"))

LINES = [
    "Sara Al-Otaibi - Data Analyst",
    "sara@example.com | +966 55 000 1111 | Jeddah",
    "",
    "EXPERIENCE",
    "Data Analyst, Northwind Retail (2020 - 2024)",
    "  * Built weekly sales dashboards in Power BI used by 40 store managers.",
    "  * Automated the stock forecast with Python; error down 18%.",
    "Junior Analyst, Contoso Bank (2018 - 2020)",
    "  * Cleaned and joined 12 data sources into one warehouse.",
    "",
    "EDUCATION",
    "B.Sc. Statistics, King Abdulaziz University, 2018",
    "",
    "SKILLS: SQL, Python (pandas), R, Tableau, Excel, A/B testing",
]


def standard(path, compress, font="Helvetica", size=11):
    c = canvas.Canvas(path, pagesize=A4, pageCompression=compress)
    y = 800
    for i, line in enumerate(LINES):
        c.setFont(font if i else font + "-Bold" if font in ("Helvetica", "Courier") else font, size + (6 if i == 0 else 0))
        c.drawString(56, y, line)
        y -= size * 1.6
    c.showPage()
    c.setFont(font, 9)
    c.drawString(56, 800, "Page two: references available on request.")
    c.drawRightString(540, 40, "2 / 2")
    c.save()


def ttf(path, font):
    c = canvas.Canvas(path, pagesize=letter)
    t = c.beginText(60, 740)
    t.setFont(font, 12)
    for line in LINES:
        t.textLine(line)
    t.setCharSpace(1.5)
    t.textLine("Character spaced line")
    t.setCharSpace(0)
    t.setWordSpace(6)
    t.textLine("Word spaced line here")
    t.setWordSpace(0)
    t.setHorizScale(80)
    t.textLine("Horizontally scaled line")
    t.setHorizScale(100)
    t.setRise(4)
    t.textOut("raised ")
    t.setRise(0)
    t.textLine("and back")
    t.setLeading(30)
    t.textLine("Leading changed")
    t.textLine("Done: naïve café — “quoted”")
    c.drawText(t)
    c.save()


def rotated(path):
    c = canvas.Canvas(path, pagesize=landscape(A4))
    c.setPageRotation(90)
    c.setFont("Times-Roman", 14)
    for i, line in enumerate(LINES[:8]):
        c.drawString(60, 520 - i * 20, line)
    c.save()


def forms(path):
    c = canvas.Canvas(path, pagesize=A4)
    c.beginForm("header")
    c.setFont("Helvetica-Bold", 16)
    c.drawString(0, 0, "Header drawn from a form XObject")
    c.endForm()
    c.doForm("header")
    c.saveState()
    c.translate(56, 760)
    c.scale(1.2, 1.2)
    c.doForm("header")
    c.restoreState()
    c.setFont("Courier", 10)
    for i, line in enumerate(LINES[3:9]):
        c.drawString(56, 700 - i * 14, line)
    c.translate(300, 300)
    c.rotate(30)
    c.setFont("Helvetica", 12)
    c.drawString(0, 0, "Rotated with cm")
    c.save()


def columns(path):
    c = canvas.Canvas(path, pagesize=A4)
    c.setFont("Helvetica", 10)
    left = LINES
    right = ["Certifications", "AWS Certified Data Analytics", "Google Data Analytics", "", "Languages", "Arabic (native)", "English (C1)"]
    for i, line in enumerate(left):
        c.drawString(40, 780 - i * 13, line)
    for i, line in enumerate(right):
        c.drawString(330, 780 - i * 13, line)
    c.setFont("Helvetica", 4)
    c.drawString(40, 100, "tiny footnote text")
    c.setFont("Helvetica", 30)
    c.drawString(40, 150, "BIG")
    c.drawString(40, 150, "BIG")  # drawn twice, as fake bold
    c.drawString(40.4, 150.2, "BIG")
    c.save()


standard(f"{out}/reportlab-helvetica.pdf", 1)
standard(f"{out}/reportlab-courier-plain.pdf", 0, font="Courier", size=10)
standard(f"{out}/reportlab-times.pdf", 1, font="Times-Roman", size=12)
ttf(f"{out}/reportlab-dejavu.pdf", "DejaVu")
ttf(f"{out}/reportlab-liberation-serif.pdf", "LibSerif")
rotated(f"{out}/reportlab-rotated.pdf")
forms(f"{out}/reportlab-forms.pdf")
columns(f"{out}/reportlab-columns.pdf")
