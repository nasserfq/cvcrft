# The CV PDFs embed Liberation Sans (metric-compatible with Helvetica/Arial,
# SIL OFL 1.1, vendor/fonts/liberation-sans) instead of Prawn's built-in
# Helvetica. The built-in font is not embedded and carries no widths, so each
# viewer substitutes its own: Chrome on iPhone drew "•" with no advance and
# glued it to the next word. An embedded font draws the same everywhere.
module PdfFonts
  FAMILY = "Seera Sans".freeze
  DIR = Rails.root.join("vendor", "fonts", "liberation-sans")
  FILES = {
    normal: "LiberationSans-Regular.ttf",
    bold: "LiberationSans-Bold.ttf",
    italic: "LiberationSans-Italic.ttf",
    bold_italic: "LiberationSans-BoldItalic.ttf"
  }.freeze

  module_function

  # Registers the family on this document and returns its name, for
  # `pdf.font PdfFonts.apply(pdf) do ... end`.
  def apply(pdf)
    pdf.font_families.update(FAMILY => FILES.transform_values { |file| DIR.join(file).to_s })
    FAMILY
  end
end
