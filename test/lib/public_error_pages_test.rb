require "test_helper"

# public/*.html are served without Rails, so each one carries its own copy of
# the theme boot and the Seera palette (see shared/_theme_boot), gold spark
# included.
class PublicErrorPagesTest < ActiveSupport::TestCase
  PAGES = %w[400 404 404.en 406-unsupported-browser 422 500 maintenance].freeze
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
      first, second = name.end_with?(".en") ? %w[en ar] : %w[ar en]
      assert_match(/<html lang="#{first}" dir="#{first == "ar" ? "rtl" : "ltr"}">/, html)
      assert_match(/lang="#{second}" dir="#{second == "ar" ? "rtl" : "ltr"}"/, html)
      assert_match(/<a href="\/" class="btn btn-p">/, html)
    end
  end

  test "404.en.html is 404.html with English first" do
    ar, en = %w[404 404.en].map { |name| Rails.root.join("public/#{name}.html").read }
    ar_main, en_main = [ ar, en ].map { |html| html[/<main>.*<\/main>/m] }

    assert_operator en_main.index("The page you were looking for"), :<, en_main.index("الصفحة التي تبحث عنها")
    assert_operator ar_main.index("الصفحة التي تبحث عنها"), :<, ar_main.index("The page you were looking for")
    assert_equal ar[/<style>.*<\/style>/m], en[/<style>.*<\/style>/m]
  end
end
