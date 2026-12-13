# PDFs Prawn draws (the gem the app renders CVs with), for rust/fixtures/pdf_text (make.sh).
require "prawn"
require "prawn/table"

out = ARGV.fetch(0)
lib = "/usr/share/fonts/truetype/liberation"

Prawn::Document.generate("#{out}/prawn-helvetica.pdf") do |pdf|
  pdf.text "Khalid Al-Zahrani", size: 22, style: :bold
  pdf.text "Mechanical Engineer · khalid@example.com"
  pdf.move_down 10
  pdf.text "Experience", size: 14, style: :bold
  [ "Maintained 30 compressors at a gas plant; downtime down 12%.",
   "Led a 5-person shutdown team over 21 days." ].each { |l| pdf.text "• #{l}" }
  pdf.table([ [ "Year", "Role" ], [ "2019", "Engineer" ], [ "2023", "Senior Engineer" ] ])
  pdf.start_new_page
  pdf.text_box "Boxed text at a fixed place", at: [ 100, 500 ], width: 200
  pdf.draw_text "Drawn text", at: [ 300, 300 ], size: 9
end

Prawn::Document.generate("#{out}/prawn-liberation.pdf") do |pdf|
  pdf.font_families.update("Lib" => { normal: "#{lib}/LiberationSans-Regular.ttf", bold: "#{lib}/LiberationSans-Bold.ttf" })
  pdf.font "Lib"
  pdf.text "Noura Al-Saud", size: 24, style: :bold
  pdf.text "HR Business Partner — Riyadh — noura@example.com"
  pdf.text "Résumé with accents: naïve, café, Zürich, “quotes”, €, ±, ½", size: 10
  pdf.move_down 8
  pdf.text "Summary", style: :bold
  pdf.text "Ten years across talent acquisition, performance reviews and Saudization programmes. " * 4,
           leading: 2, align: :justify
  pdf.column_box([ 0, pdf.cursor ], columns: 2, width: pdf.bounds.width) do
    pdf.text("Column text keeps flowing across two columns for layout checks. " * 20)
  end
end

# No text at all (a scan with nothing to read): the analysis' text_extraction_failed.
Prawn::Document.generate("#{out}/prawn-blank.pdf") do |pdf|
  pdf.stroke_rectangle [ 50, 700 ], 300, 200
  pdf.fill_circle [ 200, 400 ], 40
end
