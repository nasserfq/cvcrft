require "test_helper"

class ResumesControllerTest < ActionDispatch::IntegrationTest
  setup do
    @user = users(:one)
    @other_user = users(:two)
    sign_in @user

    # Create a resume for testing
    @resume = Resume.create!(
      user: @user,
      complete_name: "Test User",
      email: "resume-test-#{SecureRandom.hex(4)}@example.com",
      phone_number: "123456789",
      is_draft: false
    )
  end

  test "should redirect to login when not authenticated" do
    sign_out @user
    get resumes_url
    assert_response :redirect
  end

  test "should get index when authenticated" do
    get resumes_url
    assert_response :success
  end

  test "index counters render the real numbers for the count-up" do
    Resume.create!(user: @user, complete_name: "Draft", email: "draft-#{SecureRandom.hex(4)}@example.com", is_draft: true, draft_data: { "current_step" => 2 })

    get resumes_url

    assert_response :success
    completed = @user.resumes.not_drafts.count
    drafts = @user.resumes.drafts.count
    assert_select ".sr-stat .sr-stat-v[data-sr-count]", 4
    assert_select ".sr-stat-v[data-sr-count=?]", drafts.to_s, text: drafts.to_s
    assert_select ".sr-stat-v[data-sr-count=?]", completed.to_s, text: completed.to_s
    assert_select "#resume-filters.sr-tabs[hidden] button[aria-pressed=true]", text: /#{I18n.t('resume.all', locale: :ar)}/
    assert_select "#resume_#{@resume.id} .sr-st.ok"
    assert_select "html.dark", count: 0
  end

  test "should get new" do
    get new_resume_url
    assert_response :success
  end

  test "new reuses existing empty starter draft" do
    starter = Resume.create!(
      user: @user,
      complete_name: "starter",
      email: @user.email,
      is_draft: true,
      draft_data: { "current_step" => 1 }
    )

    get new_resume_url

    assert_redirected_to edit_resume_path(starter, step: 1)
    assert_equal 1, @user.resumes.drafts.count
  end

  test "save_draft with new reuses existing empty starter draft" do
    starter = Resume.create!(
      user: @user,
      complete_name: "starter",
      email: @user.email,
      is_draft: true,
      draft_data: { "current_step" => 1 }
    )

    assert_no_difference("Resume.count") do
      post save_draft_resume_path("new"), params: {
        complete_name: "starter",
        email: @user.email,
        current_step: 1,
        education: "[]",
        work_experience: "[]",
        skills: "[]",
        certifications: "[]",
        languages: "[]"
      }, as: :json
    end

    assert_response :success
    assert_equal starter.id, JSON.parse(response.body)["resume_id"]
  end

  test "edit exposes updated_at with microseconds for save_draft" do
    get edit_resume_url(@resume, step: 1)

    assert_response :success
    assert_includes response.body, "window.resumeData.updated_at = \"#{@resume.reload.updated_at.iso8601(6)}\""
  end

  test "save_draft chains on the updated_at each save returns" do
    base = @resume.updated_at.iso8601(6)

    [ "Tab A first", "Tab A second" ].each_with_index do |name, i|
      travel (i + 1).seconds do
        post save_draft_resume_path(@resume), params: { complete_name: name, current_step: 1, base_updated_at: base }, as: :json
      end
      assert_response :success
      body = JSON.parse(response.body)
      assert_equal @resume.reload.updated_at.iso8601(6), body["updated_at"]
      assert_operator Time.iso8601(body["updated_at"]), :>, Time.iso8601(base)
      assert_equal name, @resume.draft_data["complete_name"]
      base = body["updated_at"]
    end
  end

  test "save_draft answers 409 and keeps the draft when base_updated_at is stale" do
    stale = @resume.updated_at.iso8601(6)
    travel 1.second do
      post save_draft_resume_path(@resume), params: { complete_name: "Tab A", city: "Riyadh", base_updated_at: stale, saved_at: "tab-a-1" }, as: :json
    end
    assert_response :success
    current = JSON.parse(response.body)["updated_at"]

    travel 2.seconds do
      post save_draft_resume_path(@resume), params: { complete_name: "Tab B stale", city: "Dammam", base_updated_at: stale }, as: :json
    end

    assert_response :conflict
    # saved_at echoes the stored write's stamp, so tab A could tell it was its own.
    assert_equal({ "error" => "stale", "updated_at" => current, "saved_at" => "tab-a-1" }, JSON.parse(response.body))
    @resume.reload
    assert_equal [ "Tab A", "Riyadh" ], @resume.draft_data.values_at("complete_name", "city")
    assert_equal current, @resume.updated_at.iso8601(6)
  end

  test "save_draft without base_updated_at still overwrites" do
    @resume.save_draft({ complete_name: "Elsewhere" })

    post save_draft_resume_path(@resume), params: { complete_name: "No base" }, as: :json

    assert_response :success
    assert_equal "No base", @resume.reload.draft_data["complete_name"]
    assert_equal @resume.updated_at.iso8601(6), JSON.parse(response.body)["updated_at"]
  end

  test "should create resume" do
    assert_difference("Resume.count") do
      post resumes_url, params: {
        resume: {
          complete_name: "New User",
          email: "new-user-#{SecureRandom.hex(4)}@example.com",
          phone_number: "987654321"
        }
      }
    end
    assert_redirected_to resume_url(Resume.last)
  end

  test "should show resume" do
    get resume_url(@resume)
    assert_response :success
  end

  test "should not show other user's resume" do
    other_resume = Resume.create!(
      user: @other_user,
      complete_name: "Other User",
      email: "other-resume-#{SecureRandom.hex(4)}@example.com",
      is_draft: false
    )
    get resume_url(other_resume)
    # Should redirect or return not found
    assert_includes [ 302, 404 ], response.status
  end

  test "should get edit" do
    get edit_resume_url(@resume)
    assert_response :success
  end

  test "should update resume" do
    patch resume_url(@resume), params: {
      resume: { complete_name: "Updated Name" }
    }
    assert_redirected_to resume_url(@resume)
    @resume.reload
    assert_equal "Updated Name", @resume.complete_name
  end

  test "final submit finishes the draft in place and replaces its sections" do
    draft = Resume.create!(user: @user, complete_name: "Draft", email: "draft-#{SecureRandom.hex(4)}@example.com", is_draft: true)
    draft.skills.create!(category: "Old", skill_names: [ "Stale" ])
    params = { resume: {
      complete_name: "Sara Ali", email: "sara-#{SecureRandom.hex(4)}@example.com",
      work_experiences_attributes: [ { job_title: "Engineer", company: "Acme", start_date: "2020-01", responsibilities: [ "Built APIs" ] } ],
      skills_attributes: [ { category: "Backend", skill_names: [ "Ruby" ] } ]
    } }

    assert_no_difference("Resume.count") do
      2.times do
        patch resume_url(draft), params: params, as: :json
        assert_response :success
      end
    end

    body = response.parsed_body
    draft.reload
    assert_equal draft.id, body["id"]
    assert_equal draft.updated_at.iso8601(6), body["updated_at"]
    assert_equal "/api/export_pdf?resume_id=#{draft.id}", body["download_url"]
    assert_not draft.is_draft
    assert_equal "Sara Ali", draft.complete_name
    assert_equal [ "Backend" ], draft.skills.map(&:category)
    assert_equal [ "Engineer" ], draft.work_experiences.map(&:job_title)
  end

  test "final submit keeps the draft unchanged when the resume is invalid" do
    draft = Resume.create!(user: @user, complete_name: "Draft", email: "draft-#{SecureRandom.hex(4)}@example.com", is_draft: true)
    draft.skills.create!(category: "Kept", skill_names: [ "Ruby" ])

    patch resume_url(draft), params: { resume: { complete_name: "", email: "x@example.com" } }, as: :json

    assert_response :unprocessable_entity
    assert response.parsed_body["errors"]["complete_name"].present?
    draft.reload
    assert draft.is_draft
    assert_equal [ "Kept" ], draft.skills.map(&:category)
  end

  test "autosave after a final submit chains on the updated_at it returned" do
    patch resume_url(@resume), params: { resume: { complete_name: "Final", email: @resume.email } }, as: :json
    base = response.parsed_body["updated_at"]

    travel 1.second do
      post save_draft_resume_path(@resume), params: { complete_name: "Later", current_step: 4, base_updated_at: base }, as: :json
    end

    assert_response :success
    assert_not @resume.reload.is_draft
  end

  test "save_draft keeps a finished resume finished" do
    post save_draft_resume_path(@resume), params: { complete_name: "Edited", current_step: 2 }, as: :json

    assert_response :success
    assert_not @resume.reload.is_draft
    assert_equal "Edited", @resume.draft_data["complete_name"]
  end

  test "resume_draft opens the draft without finishing it" do
    draft = Resume.create!(user: @user, complete_name: "Draft", email: "draft-#{SecureRandom.hex(4)}@example.com",
                           is_draft: true, draft_data: { "current_step" => 3 })

    post resume_draft_resume_url(draft)

    assert_redirected_to edit_resume_path(draft, step: 3)
    assert draft.reload.is_draft
  end

  test "resume_draft refuses a finished resume" do
    post resume_draft_resume_url(@resume, format: :json)

    assert_response :unprocessable_entity
  end

  test "work experiences have no create route" do
    assert_raises(ActionController::RoutingError) do
      Rails.application.routes.recognize_path("/resumes/#{@resume.id}/work_experiences", method: :post)
    end
  end

  test "should destroy resume" do
    assert_difference("Resume.count", -1) do
      delete resume_url(@resume)
    end
    assert_redirected_to resumes_url
  end

  test "generate_pdf passes selected ATS template" do
    ResumeDraftSync.expects(:sync!).never
    ResumePdfService.expects(:generate_pdf).with(@resume, has_entry(template: "minimalist_real_estate")).returns("%PDF-1.4")

    get generate_pdf_resume_url(@resume), params: { template: "minimalist_real_estate" }

    assert_response :success
    assert_equal "application/pdf", response.media_type
  end

  test "generate_pdf answers 429 after 10 PDFs in a minute" do
    ActiveSupport::Cache::NullStore.any_instance.stubs(:increment).returns(11)
    ResumePdfService.expects(:generate_pdf).never

    get generate_pdf_resume_url(@resume)

    assert_response :too_many_requests
    assert_equal I18n.t("ux_i18n.resumes.pdf_rate_limited", locale: :ar), response.body
  end

  test "generate_pdf preview syncs draft data before rendering" do
    @resume.update!(
      draft_data: {
        "complete_name" => "Preview Name",
        "email" => @resume.email,
        "work_experience" => [].to_json
      }
    )

    ResumeDraftSync.expects(:sync!).with(@resume).returns(@resume)
    ResumePdfService.expects(:generate_pdf).with(@resume, has_entry(template: "harvard_classic")).returns("%PDF-1.4")

    get generate_pdf_resume_url(@resume), params: { preview: "true", template: "harvard_classic" }

    assert_response :success
    assert_equal "application/pdf", response.media_type
  end

  test "generate_pdf preview answers 422 with the field error for a future work start date" do
    @resume.update!(
      draft_data: {
        "complete_name" => "Preview Name",
        "email" => @resume.email,
        "work_experience" => [ { "job_title" => "Engineer", "company" => "Acme", "start_date" => "2099-01" } ].to_json
      }
    )

    get generate_pdf_resume_url(@resume), params: { preview: "true" }

    assert_response :unprocessable_entity
    assert_equal "Start date cannot be in the future", response.body
  end

  test "generate_pdf preview answers 422 for an end date before the start date" do
    @resume.update!(
      draft_data: {
        "email" => @resume.email,
        "work_experience" => [ { "job_title" => "Engineer", "company" => "Acme", "start_date" => "2022-01", "end_date" => "2019-03" } ].to_json
      }
    )

    get generate_pdf_resume_url(@resume, format: :json), params: { preview: "true" }

    assert_response :unprocessable_entity
    assert_equal [ "End date must be after start date" ], response.parsed_body["errors"]
  end

  test "generate_pdf falls back to default template for invalid key" do
    # The default is the first entry in AtsStyleCatalog, i.e. original_classic.
    ResumePdfService.expects(:generate_pdf).with(@resume, has_entry(template: "original_classic")).returns("%PDF-1.4")

    get generate_pdf_resume_url(@resume), params: { template: "not_valid" }

    assert_response :success
    assert_equal "application/pdf", response.media_type
  end
end
