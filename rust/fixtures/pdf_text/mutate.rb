# Damaged and edited copies of the fixture PDFs, for rust/fixtures/pdf-text-cross-check:
#   bundle exec ruby rust/fixtures/pdf_text/mutate.rb OUT_DIR [PER_KIND]
# Raw damage (truncation, flipped bytes, changed digits, lost lines) plus edits appended as an
# incremental update (a page's content, a font, a ToUnicode CMap rewritten), so the edits reach
# the text even where the original streams are compressed. Seeded, so every run makes the same files.
require "bundler/setup"
require "pdf/reader"
require "fileutils"

out = ARGV.fetch(0)
per_kind = Integer(ARGV.fetch(1, "4"))
FileUtils.mkdir_p(out)
root = File.expand_path("../../..", __dir__)
sources = Dir["#{__dir__}/files/*.pdf"].sort + Dir["#{root}/public/generated_cvs/*.pdf"].sort

# PDF syntax for a value the gem read.
def pdf(value)
  case value
  when Hash then "<< " + value.map { |k, v| "#{pdf(k)} #{pdf(v)}" }.join(" ") + " >>"
  when Array then "[ " + value.map { |v| pdf(v) }.join(" ") + " ]"
  when Symbol then "/" + value.to_s.gsub(/[^!-~]|[#()<>\[\]{}\/%]/) { |c| c.bytes.map { |b| format("#%02X", b) }.join }
  when String then "<" + value.unpack1("H*") + ">"
  when PDF::Reader::Reference then "#{value.id} #{value.gen} R"
  when Float then format("%.4f", value)
  when nil then "null"
  else value.to_s
  end
end

# The file with `replacements` (ref => [dict, stream data or nil]) appended as an incremental update.
def update(data, objects, replacements)
  body = +""
  offsets = {}
  replacements.each do |ref, (dict, stream)|
    offsets[ref] = data.bytesize + body.bytesize
    if stream
      dict = dict.except(:Filter, :DecodeParms).merge(Length: stream.bytesize)
      body << "#{ref.id} #{ref.gen} obj\n#{pdf(dict)}\nstream\n#{stream}\nendstream\nendobj\n"
    else
      body << "#{ref.id} #{ref.gen} obj\n#{pdf(dict)}\nendobj\n"
    end
  end
  xref = data.bytesize + body.bytesize
  body << "xref\n0 1\n0000000000 65535 f \n"
  offsets.sort_by { |ref, _| ref.id }.each do |ref, offset|
    body << "#{ref.id} 1\n#{format('%010d', offset)} #{format('%05d', ref.gen)} n \n"
  end
  trailer = { Size: objects.trailer[:Size], Root: objects.trailer[:Root], Prev: PDF::Reader::Buffer.new(StringIO.new(data)).find_first_xref_offset }
  body << "trailer\n#{pdf(trailer)}\nstartxref\n#{xref}\n%%EOF\n"
  data.b + body.b
end

def content_edit(text, rng)
  lines = text.b.split("\n", -1)
  case rng.rand(8)
  when 0 then text.b.sub(/\d+(\.\d+)?/) { |m| (m.to_f * rng.rand(0.0..3.0)).round(rng.rand(0..3)).to_s }
  when 1 then lines.tap { |l| l.delete_at(rng.rand(l.size)) }.join("\n")
  when 2 then lines.tap { |l| l.insert(rng.rand(l.size + 1), l.sample(random: rng)) }.join("\n")
  when 3 then text.b.gsub(/(-?\d+(\.\d+)?) (-?\d+(\.\d+)?) Td/) { "#{$1} #{(-$3.to_f).round(2)} Td" }
  when 4 then text.b.sub(/\/[A-Za-z0-9+_]+ [\d.]+ Tf/) { |m| m.sub(/[\d.]+ Tf/, "#{rng.rand(-12..40)} Tf") }
  when 5 then text.b.gsub(/\bT[JjcwzLs]\b/) { |m| rng.rand(6).zero? ? %w[TJ Tj ' " Tc Tw].sample(random: rng) : m }
  when 6 then text.b.sub(/\d+ (\d+ ){4}\d+ (cm|Tm)/) { |m| m.split.each_with_index.map { |t, i| i == 6 ? t : (t.to_f * rng.rand(-2.0..2.0)).round(3) }.join(" ") }
  else text.b.insert(rng.rand(text.bytesize + 1), [ "q ", "Q ", "BT ", "ET ", "T* ", "(x) Tj ", "[(a) 120 (b)] TJ ", "0 0 Td " ].sample(random: rng))
  end
end

def font_edit(font, objects, rng)
  font = font.dup
  case rng.rand(7)
  when 0 then font.delete(:ToUnicode)
  when 1 then font[:Encoding] = %i[WinAnsiEncoding MacRomanEncoding StandardEncoding Identity-H].sample(random: rng)
  when 2 then font[:Encoding] = { Type: :Encoding, Differences: [ rng.rand(30..120), :A, :quoteright, :uni0627, :space, :fi, :Euro, :zzz ] }
  when 3
    widths = objects.deref(font[:Widths])
    font[:Widths] = widths.map { |w| rng.rand(5).zero? ? rng.rand(-100..2000) : w } if widths.is_a?(Array)
  when 4 then font[:FirstChar] = objects.deref(font[:FirstChar]).to_i + rng.rand(-3..3)
  when 5 then font[:Subtype] = %i[Type1 TrueType Type3 Type0 MMType1].sample(random: rng)
  else font[:BaseFont] = %i[Helvetica Courier-Bold Symbol ZapfDingbats Times-Italic Unknown].sample(random: rng)
  end
  font
end

def cmap_edit(text, rng)
  text = text.b
  case rng.rand(4)
  when 0 then text.sub(/<([0-9A-Fa-f]+)>\s*<([0-9A-Fa-f]+)>\s*(?=\n|<|endbf)/) { "<#{$1}> <#{rng.rand(0x20..0xFFFF).to_s(16).rjust(4, '0')}>" }
  when 1 then text.sub(/beginbfrange.*?\n/m) { |m| m + "<0000> <00FF> <0041>\n" }
  when 2 then text.sub(/<([0-9A-Fa-f]{4})>/) { "<D83D#{$1}>" }
  else text.sub(/\d+ beginbf(char|range)/) { |m| m.sub(/\d+/, rng.rand(0..9).to_s) }
  end
end

made = 0
sources.each_with_index do |path, index|
  data = File.binread(path)
  name = File.basename(path, ".pdf")
  rng = Random.new(1000 + index)
  write = ->(kind, i, bytes) { File.binwrite("#{out}/#{name}-#{kind}-#{i}.pdf", bytes) && made += 1 }

  per_kind.times do |i|
    write.("cut", i, data.byteslice(0, rng.rand(data.bytesize)))
    flipped = data.b.dup
    position = rng.rand(data.bytesize)
    flipped.setbyte(position, flipped.getbyte(position) ^ (1 << rng.rand(8)))
    write.("flip", i, flipped)
    digits = data.b.enum_for(:scan, /\d/).map { Regexp.last_match.begin(0) }
    digit = data.b.dup
    digit.setbyte(digits.sample(random: rng), rng.rand(48..57))
    write.("digit", i, digit)
    lines = data.b.split("\n", -1)
    lines.delete_at(rng.rand(lines.size))
    write.("line", i, lines.join("\n"))
  end

  objects = PDF::Reader::ObjectHash.new(StringIO.new(data))
  pages = PDF::Reader.new(StringIO.new(data)).pages
  contents = pages.flat_map { |page| Array(page.page_object[:Contents]) }.grep(PDF::Reader::Reference)
  fonts = pages.flat_map { |page| objects.deref(objects.deref(page.attributes[:Resources])&.dig(:Font))&.values || [] }
    .grep(PDF::Reader::Reference).uniq
  cmaps = fonts.filter_map { |ref| objects[ref][:ToUnicode] }.grep(PDF::Reader::Reference).uniq

  (per_kind * 3).times do |i|
    ref = contents.sample(random: rng)
    stream = objects[ref]
    write.("content", i, update(data, objects, ref => [ stream.hash, content_edit(stream.unfiltered_data, rng) ]))
  end
  (per_kind * 2).times do |i|
    ref = fonts.sample(random: rng) or break
    write.("font", i, update(data, objects, ref => [ font_edit(objects[ref], objects, rng), nil ]))
  end
  per_kind.times do |i|
    ref = cmaps.sample(random: rng) or break
    stream = objects[ref]
    write.("cmap", i, update(data, objects, ref => [ stream.hash, cmap_edit(stream.unfiltered_data, rng) ]))
  end
end
warn "#{made} PDFs in #{out}"
