require "test_helper"

# public/*.html are served without Rails, so each one carries its own copy of
# the theme boot and the Seera palette (see shared/_theme_boot), gold spark
# included.
class PublicErrorPagesTest < ActiveSupport::TestCase
  PAGES = %w[400 404 406-unsupported-browser 422 500 maintenance].freeze
  OFF_PALETTE = /#7B2FF7|#9d5cff|#2EF2A3|123, ?47, ?247|46, ?242, ?163|#d30001|#c9a65e|#a8842f|#6f5418|#c8a96a|200, ?169, ?106/i

  PAGES.each do |name|
    test "#{name}.html follows the saved or OS theme in the Seera palette" do
      html = Rails.root.join("public", "#{name}.html").read

      assert_includes html, "localStorage.getItem('seera-theme')"
      assert_includes html, "prefers-color-scheme: dark"
      assert_match(/<meta name="theme-color" content="#ffffff" media="\(prefers-color-scheme: light\)">/, html)
      assert_match(/<meta name="theme-color" content="#050a07" media="\(prefers-color-scheme: dark\)">/, html)
      assert_includes html, "#0b7f48"
      assert_includes html, 'fill="#d6b877"'
      assert_no_match OFF_PALETTE, html
      assert_no_match(/<html[^>]*class="[^"]*dark/, html)
      assert_match(/<html lang="ar" dir="rtl">/, html)
      assert_match(/lang="en" dir="ltr"/, html)
      assert_match(/<a href="\/" class="btn btn-p">/, html)
    end
  end
end
