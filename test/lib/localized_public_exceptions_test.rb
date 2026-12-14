require "test_helper"

# 404s in the visitor's language: ?locale=en or the en locale cookie gets
# public/404.en.html (English first), anyone else public/404.html.
class LocalizedPublicExceptionsTest < ActiveSupport::TestCase
  AR = Rails.root.join("public/404.html").read
  EN = Rails.root.join("public/404.en.html").read

  def not_found(query: "", cookie: nil)
    env = Rack::MockRequest.env_for("/404?#{query}", "HTTP_ACCEPT" => "text/html")
    env["HTTP_COOKIE"] = cookie if cookie
    status, headers, body = LocalizedPublicExceptions.new(Rails.public_path.to_s).call(env)
    assert_equal 404, status
    assert_equal "text/html; charset=utf-8", headers["content-type"].downcase
    body.join
  end

  test "Arabic first by default and for Arabic visitors" do
    assert_equal AR, not_found
    assert_equal AR, not_found(query: "locale=ar", cookie: "locale=en")
    assert_equal AR, not_found(cookie: "locale=ar")
    assert_equal AR, not_found(query: "locale=fr")
    assert_equal AR, not_found(query: "locale[]=en")
  end

  test "English first for ?locale=en or the en cookie" do
    assert_equal EN, not_found(query: "locale=en")
    assert_equal EN, not_found(query: "locale=en", cookie: "locale=ar")
    assert_equal EN, not_found(cookie: "locale=en")
    assert_equal EN, not_found(query: "locale=fr", cookie: "locale=en")
  end

  test "leaves the locale as it found it" do
    I18n.with_locale(:ar) { not_found(query: "locale=en") && assert_equal(:ar, I18n.locale) }
  end

  test "is the app's exceptions app" do
    assert_kind_of LocalizedPublicExceptions, Rails.application.config.exceptions_app
  end
end
