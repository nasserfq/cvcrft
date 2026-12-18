require "test_helper"

# Pages with their own <html> render layouts/_sentry as the app layout does,
# so the browser SDK reports their page loads too.
class SentryBrowserMonitoringTest < ActionDispatch::IntegrationTest
  setup do
    ENV["SENTRY_DSN"] = "https://key@o1.ingest.example/2"
    Rails.env.stubs(:production?).returns(true)
  end

  teardown { ENV.delete("SENTRY_DSN") }

  test "the edge-cached home page carries the monitoring entry" do
    get "/"
    assert_equal "max-age=0, public, s-maxage=60", response.headers["Cache-Control"]
    assert_monitoring "HomeController#index"
  end

  test "the login page carries the monitoring entry" do
    get "/login"
    assert_monitoring "AuthController#login"
  end

  test "privacy and an SEO page carry the monitoring entry" do
    get "/privacy"
    assert_monitoring "PagesController#privacy"
    get "/jobs"
    assert_monitoring "SeoController#cities_index"
  end

  test "nothing without a DSN" do
    ENV.delete("SENTRY_DSN")
    get "/login"
    assert_select "meta[name=sentry-dsn]", 0
    assert_select "script[src*=monitoring]", 0
  end

  private

  def assert_monitoring(route)
    assert_response :success
    assert_select "meta[name=sentry-dsn][content=?]", ENV["SENTRY_DSN"]
    assert_select "meta[name=sentry-route][content=?]", route
    assert_select "script[type=module][src*=monitoring]", 1
    assert_match(/monitoring[^>]*>; rel=modulepreload/, response.headers["Link"])
  end
end
