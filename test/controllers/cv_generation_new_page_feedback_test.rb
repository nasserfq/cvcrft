require "test_helper"

# The standalone CV generation page reports problems in a glass toast and the
# inline error box, never with window.alert(), and its plain-DOM fallback uses
# real HTML class attributes.
class CvGenerationNewPageFeedbackTest < ActionDispatch::IntegrationTest
  setup do
    @user = users(:one)
    sign_in @user
    @user.resumes.create!(complete_name: "Test User", is_draft: false,
                   email: "cvgen-feedback-#{SecureRandom.hex(4)}@example.com")
  end

  test "page uses the toast helper instead of alert and has no className in innerHTML" do
    get new_cv_generation_url
    assert_response :success

    body = response.body
    generator = Rails.root.join("frontend/vite/entrypoints/cv_generation.jsx").read
    [ body, generator ].each { |source| assert_no_match(/(?<![\w.])alert\(/, source) }
    assert_includes body, "window.cvToast = function"
    assert_select "#cv-toast-region", 1
    assert_no_match(/innerHTML = '<div className=/, generator)
    assert_includes generator, "setUpgradeUrl(window.cvSafeUrl(errorPayload && errorPayload.upgrade_url))"
  end

  test "the generator comes from Vite, not unpkg and in-browser Babel" do
    get new_cv_generation_url
    assert_response :success

    assert_no_match(/unpkg\.com|text\/babel/, response.body)
    assert_match(%r{<script src="[^"]*cv_generation[^"]*\.js" crossorigin="anonymous" type="module">}, response.body)
  end
end
