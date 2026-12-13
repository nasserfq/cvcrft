#!/usr/bin/env bash
# Draws the fixture PDFs pdf_reader's tests compare with pdf-reader (rust/app/src/pdf_reader).
# Needs Chrome, LibreOffice, Python's reportlab and the app's bundle. Then run expected.rb.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
out="$here/files"
mkdir -p "$out"
python3 "$here/src/reportlab_cvs.py" "$out"
(cd "$root" && bundle exec ruby "$here/src/prawn_cvs.rb" "$out")
for name in cv_en cv_ar cv_mixed; do
  google-chrome --headless --no-sandbox --disable-gpu --no-pdf-header-footer \
    --print-to-pdf="$out/chrome-$name.pdf" "file://$here/src/$name.html" 2>/dev/null
done
tmp="$(mktemp -d)"
for name in cv_en cv_ar; do
  libreoffice --headless --convert-to pdf:writer_pdf_Export --outdir "$tmp" "$here/src/$name.html" >/dev/null 2>&1
  mv "$tmp/$name.pdf" "$out/libreoffice-$name.pdf"
done
rm -rf "$tmp"
ls -la "$out"
