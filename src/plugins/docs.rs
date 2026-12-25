/// Built-in document and Office skills with lazy Python venv bootstrap recipes.
pub const XLSX_INSTRUCTIONS: &str = "\
## Skill: @xlsx (Styled Formula-Driven Excel Workbooks)
- Bootstrap Python once if `openpyxl` is missing:
  `VENV=~/.local/share/kiko/docvenv; [ -d \"$VENV\" ] || python3 -m venv \"$VENV\"; \"$VENV/bin/python\" -c 'import openpyxl' 2>/dev/null || \"$VENV/bin/pip\" install -q openpyxl`
- NEVER hardcode calculated totals, averages, ratios, or lookups. Write LIVE Excel formulas (`=SUM(...)`, `=AVERAGE(...)`, `=IFERROR(...)`, `=SUMIFS(...)`, `=INDEX/MATCH`).
- Separate sheets cleanly: `Assumptions` (blue text inputs), `Calculations` (black formula cells), `Summary` (KPI cards + openpyxl Bar/Line charts).
- Format every sheet: bold header fill, number formats (`$#,##0.00`, `0.0%`, `#,##0`), thin light borders, frozen header row (`ws.freeze_panes`), auto-fitted column widths (+4 padding), landscape print setup.
- Verify after building: run `libreoffice --headless --convert-to xlsx --outdir /tmp/chk <file.xlsx>` (recalculates formulas), then scan every cell value with Python for `#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`. Fix any error before finishing.";

pub const DOCX_INSTRUCTIONS: &str = "\
## Skill: @docx (Styled Word Documents)
- Bootstrap `python-docx` in `~/.local/share/kiko/docvenv` if missing.
- Use explicit heading hierarchy (`Heading 1`/`2`/`3`), cohesive font palette (e.g. Liberation Sans / Inter), 0.75-1.0 in margins, header/footer with page numbers, styled tables (header fill, subtle horizontal rules, cell padding).
- Verify layout: `libreoffice --headless --convert-to pdf <file.docx>` and confirm page count & text via `pdftotext` or `pdftoppm`.";

pub const PPTX_INSTRUCTIONS: &str = "\
## Skill: @pptx (Styled PowerPoint Presentations)
- Bootstrap `python-pptx` in `~/.local/share/kiko/docvenv` if missing.
- Use 16:9 widescreen (`13.333 x 7.5 in`), cohesive 3-color palette, large readable typography (title 28-36pt, body 16-20pt), max 4-5 concise bullets per slide, visual variety (title slide, KPI cards, comparison tables, native charts, section dividers).
- Verify layout: `libreoffice --headless --convert-to pdf <file.pptx>` and inspect slide count via `pdftotext`.";

pub const PDF_INSTRUCTIONS: &str = "\
## Skill: @pdf (Create, Merge, Split, Extract PDFs)
- For styled reports/invoices/resumes: write clean semantic HTML+CSS (`@page { size: A4; margin: 16mm; }`) and render silently via `google-chrome` or `chromium` with `--headless=new --no-pdf-header-footer --print-to-pdf=<out.pdf> file://<abs.html>`.
- For programmatic PDFs, merging, splitting, or extraction: bootstrap `pypdf`/`reportlab` in `~/.local/share/kiko/docvenv` if missing, or use `gs` / `pdftoppm`.
- Verify generated PDF exists, is non-empty, and inspect extracted text/page count before finishing.";

pub const DOCS_INSTRUCTIONS: &str = "\
## Skill: @docs (CSV, Charts, SVG, Markdown, HTML Reports)
- Use `code_exec` in coder mode or `run_command` (python3) in assistant mode to transform CSV/JSON, generate SVG/HTML dashboards, or render matplotlib charts (bootstrap `matplotlib`/`pandas` in `~/.local/share/kiko/docvenv` only when needed).
- Produce self-contained outputs and verify files exist with expected row/element counts.";
