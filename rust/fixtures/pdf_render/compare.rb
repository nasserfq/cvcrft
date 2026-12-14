# frozen_string_literal: true

# Compares the PDFs Rust drew (RUST_DIR) with Prawn's (RAILS_DIR), file by file, as a reader
# sees them: pdf-reader's text runs (text, order, page, position, size) must match, positions
# within TOLERANCE points; page 1 of each is rendered with pdftoppm and their pixels compared.
# A case Rust leaves to Rails (`.unsupported`) is listed, not compared. Prints one line per
# case and a summary; exits 1 on any difference.
#
#   ruby rust/fixtures/pdf_render/compare.rb RAILS_DIR RUST_DIR [REPORT.json]
require "json"
require "pdf-reader"
require "tmpdir"

TOLERANCE = 0.01

rails_dir, rust_dir, report_path = ARGV
abort "usage: compare.rb RAILS_DIR RUST_DIR [REPORT.json]" unless rails_dir && rust_dir

def runs(path)
  PDF::Reader.new(path).pages.map do |page|
    page.runs.map { |r| [ r.text, r.x.round(4), r.y.round(4), r.font_size.round(4) ] }
  end
end

# Page 1 as 8-bit gray at 72 dpi (a PGM): width, height, bytes.
def gray(path, dir, name)
  out = File.join(dir, name)
  system("pdftoppm", "-gray", "-r", "72", "-f", "1", "-l", "1", path, out, exception: true)
  file = Dir[File.join(dir, "#{name}*.pgm")].first
  data = File.binread(file)
  _magic, width, height, _max, pixels = data.split(/\s+/, 5)
  [ width.to_i, height.to_i, pixels.bytes ]
end

# Share of pixels whose gray differs by more than 64 of 255, and the mean absolute difference.
def pixel_diff(a, b)
  return [ 1.0, 255.0 ] unless a[0] == b[0] && a[1] == b[1]

  differ = 0
  total = 0
  a[2].each_with_index do |pa, i|
    d = (pa - b[2][i]).abs
    total += d
    differ += 1 if d > 64
  end
  [ differ.fdiv(a[2].size), total.fdiv(a[2].size) ]
end

results = []
failures = []
Dir[File.join(rails_dir, "*.pdf")].sort.each do |rails_pdf|
  name = File.basename(rails_pdf, ".pdf")
  rust_pdf = File.join(rust_dir, "#{name}.pdf")
  unsupported = File.join(rust_dir, "#{name}.unsupported")
  if File.exist?(unsupported)
    results << { case: name, rails: true, reason: File.read(unsupported) }
    next
  end
  unless File.exist?(rust_pdf)
    failures << "#{name}: no Rust PDF"
    next
  end
  ours = runs(rust_pdf)
  theirs = runs(rails_pdf)
  problems = []
  problems << "pages #{ours.size} != #{theirs.size}" if ours.size != theirs.size
  max_dx = max_dy = 0.0
  theirs.each_with_index do |page, p|
    mine = ours[p] || []
    if mine.map(&:first) != page.map(&:first)
      problems << "page #{p + 1} text differs: rails #{page.map(&:first).first(40).inspect} rust #{mine.map(&:first).first(40).inspect}"
      next
    end
    page.zip(mine).each do |(t, x, y, size), (_, x2, y2, size2)|
      max_dx = [ max_dx, (x - x2).abs ].max
      max_dy = [ max_dy, (y - y2).abs ].max
      problems << "page #{p + 1} #{t.inspect} size #{size} != #{size2}" if size != size2
    end
  end
  problems << "positions off by #{max_dx.round(4)}, #{max_dy.round(4)}" if max_dx > TOLERANCE || max_dy > TOLERANCE
  share, mean = Dir.mktmpdir do |dir|
    pixel_diff(gray(rails_pdf, dir, "rails"), gray(rust_pdf, dir, "rust"))
  end
  results << { case: name, pages: theirs.size, runs: theirs.sum(&:size), max_dx: max_dx.round(4), max_dy: max_dy.round(4),
               pixels_differing: share.round(5), mean_abs_diff: mean.round(3), problems: problems }
  failures << "#{name}: #{problems.join('; ')}" unless problems.empty?
end

results.each do |r|
  if r[:rails]
    puts format("%-48s Rails (%s)", r[:case], r[:reason])
  else
    puts format("%-48s %d pages %4d runs  dx %.4f dy %.4f  pixels %.5f mean %.3f %s", r[:case], r[:pages], r[:runs],
                r[:max_dx], r[:max_dy], r[:pixels_differing], r[:mean_abs_diff], r[:problems].empty? ? "ok" : "DIFFERENT")
  end
end
drawn = results.reject { |r| r[:rails] }
puts "#{results.size} cases: #{drawn.size} drawn by Rust, #{results.size - drawn.size} left to Rails, #{failures.size} different"
if drawn.any?
  puts format("worst: dx %.4f dy %.4f, pixels differing %.5f, mean abs diff %.3f",
              drawn.map { |r| r[:max_dx] }.max, drawn.map { |r| r[:max_dy] }.max,
              drawn.map { |r| r[:pixels_differing] }.max, drawn.map { |r| r[:mean_abs_diff] }.max)
end
File.write(report_path, JSON.pretty_generate(results)) if report_path
abort failures.first(20).join("\n") unless failures.empty?
