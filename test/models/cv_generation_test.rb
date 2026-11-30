require "test_helper"

class CvGenerationTest < ActiveSupport::TestCase
  # ============================================
  # FIXTURE & SETUP TESTS
  # ============================================

  test "fixtures are valid" do
    assert cv_generations(:completed_generation).valid?, "completed_generation fixture should be valid"
    assert cv_generations(:processing_generation).valid?, "processing_generation fixture should be valid"
    assert cv_generations(:failed_generation).valid?, "failed_generation fixture should be valid"
    assert cv_generations(:draft_generation).valid?, "draft_generation fixture should be valid"
    assert cv_generations(:cv_builder_generation).valid?, "cv_builder_generation fixture should be valid"
  end

  # ============================================
  # VALIDATION TESTS
  # ============================================

  test "should not save cv_generation without job_description" do
    generation = CvGeneration.new(
      user: users(:test_user),
      ai_model: "gpt-4",
      status: "processing"
    )
    assert_not generation.valid?
    assert_includes generation.errors[:job_description], "can't be blank"
  end

  test "should not save cv_generation with job_description too short" do
    generation = CvGeneration.new(
      user: users(:test_user),
      job_description: "short",
      ai_model: "gpt-4",
      status: "processing"
    )
    assert_not generation.valid?
    assert generation.errors[:job_description].any?
  end

  test "should not save cv_generation with job_description too long" do
    generation = CvGeneration.new(
      user: users(:test_user),
      job_description: "A" * 5001,
      ai_model: "gpt-4",
      status: "processing"
    )
    assert_not generation.valid?
    assert generation.errors[:job_description].any?
  end

  test "should not save cv_generation without ai_model" do
    generation = CvGeneration.new(
      user: users(:test_user),
      job_description: "Looking for a software engineer with experience in Ruby on Rails development.",
      status: "processing"
    )
    assert_not generation.valid?
    assert_includes generation.errors[:ai_model], "can't be blank"
  end

  test "should not save cv_generation without status" do
    generation = CvGeneration.new(
      user: users(:test_user),
      job_description: "Looking for a software engineer with experience in Ruby on Rails development.",
      ai_model: "gpt-4"
    )
    assert_not generation.valid?
    assert_includes generation.errors[:status], "can't be blank"
  end

  test "should validate status inclusion" do
    valid_statuses = %w[processing completed failed cancelled draft]

    valid_statuses.each do |status|
      generation = CvGeneration.new(
        user: users(:test_user),
        job_description: "Looking for a software engineer with experience in Ruby on Rails development.",
        ai_model: "gpt-4",
        status: status
      )
      assert generation.valid?, "#{status} should be a valid status"
    end
  end

  test "should reject invalid status" do
    generation = CvGeneration.new(
      user: users(:test_user),
      job_description: "Looking for a software engineer with experience in Ruby on Rails development.",
      ai_model: "gpt-4",
      status: "invalid_status"
    )
    assert_not generation.valid?
    assert generation.errors[:status].any?
  end

  test "should validate tokens_used is non-negative" do
    generation = CvGeneration.new(
      user: users(:test_user),
      job_description: "Looking for a software engineer with experience in Ruby on Rails development.",
      ai_model: "gpt-4",
      status: "completed",
      tokens_used: -10
    )
    assert_not generation.valid?
    assert generation.errors[:tokens_used].any?
  end

  test "should allow nil tokens_used" do
    generation = CvGeneration.new(
      user: users(:test_user),
      job_description: "Looking for a software engineer with experience in Ruby on Rails development.",
      ai_model: "gpt-4",
      status: "processing",
      tokens_used: nil
    )
    assert generation.valid?
  end

  test "should allow zero tokens_used" do
    generation = CvGeneration.new(
      user: users(:test_user),
      job_description: "Looking for a software engineer with experience in Ruby on Rails development.",
      ai_model: "gpt-4",
      status: "processing",
      tokens_used: 0
    )
    assert generation.valid?
  end

  # ============================================
  # ASSOCIATION TESTS
  # ============================================

  test "cv_generation belongs to user" do
    generation = cv_generations(:completed_generation)
    assert_respond_to generation, :user
    assert_instance_of User, generation.user
  end

  test "cv_generation can optionally belong to resume" do
    generation = cv_generations(:completed_generation)
    assert_respond_to generation, :resume

    # Test with resume
    assert generation.resume.present?

    # Test without resume
    no_resume_gen = cv_generations(:processing_generation)
    assert_nil no_resume_gen.resume
    assert no_resume_gen.valid?
  end

  # ============================================
  # SCOPE TESTS
  # ============================================

  test "recent scope orders by created_at desc" do
    generations = CvGeneration.recent
    dates = generations.pluck(:created_at).compact
    assert_equal dates, dates.sort.reverse
  end

  test "by_status scope filters by status" do
    completed = CvGeneration.by_status("completed")
    completed.each do |gen|
      assert_equal "completed", gen.status
    end
  end

  test "completed scope returns only completed generations" do
    completed = CvGeneration.completed
    completed.each do |gen|
      assert_equal "completed", gen.status
    end
  end

  test "processing scope returns only processing generations" do
    processing = CvGeneration.processing
    processing.each do |gen|
      assert_equal "processing", gen.status
    end
  end

  test "failed scope returns only failed generations" do
    failed = CvGeneration.failed
    failed.each do |gen|
      assert_equal "failed", gen.status
    end
  end

  test "drafts scope returns only draft generations" do
    drafts = CvGeneration.drafts
    drafts.each do |gen|
      assert gen.is_draft
    end
  end

  test "not_drafts scope excludes draft generations" do
    not_drafts = CvGeneration.not_drafts
    not_drafts.each do |gen|
      assert_not gen.is_draft
    end
  end

  # ============================================
  # METHOD TESTS
  # ============================================

  test "completed? returns true for completed status" do
    generation = cv_generations(:completed_generation)
    assert generation.completed?
  end

  test "completed? returns false for non-completed status" do
    generation = cv_generations(:processing_generation)
    assert_not generation.completed?
  end

  test "processing? returns true for processing status" do
    generation = cv_generations(:processing_generation)
    assert generation.processing?
  end

  test "processing? returns false for non-processing status" do
    generation = cv_generations(:completed_generation)
    assert_not generation.processing?
  end

  test "failed? returns true for failed status" do
    generation = cv_generations(:failed_generation)
    assert generation.failed?
  end

  test "failed? returns false for non-failed status" do
    generation = cv_generations(:completed_generation)
    assert_not generation.failed?
  end

  test "cancelled? returns true for cancelled status" do
    generation = CvGeneration.new(status: "cancelled")
    assert generation.cancelled?
  end

  test "cancelled? returns false for non-cancelled status" do
    generation = cv_generations(:completed_generation)
    assert_not generation.cancelled?
  end

  test "draft? returns true when is_draft is true" do
    generation = cv_generations(:draft_generation)
    assert generation.draft?
  end

  test "draft? returns true when status is draft" do
    generation = CvGeneration.new(status: "draft")
    assert generation.draft?
  end

  test "draft? returns false for non-draft" do
    generation = cv_generations(:completed_generation)
    assert_not generation.draft?
  end

  test "can_be_resumed? returns true for drafts" do
    generation = cv_generations(:draft_generation)
    assert generation.can_be_resumed?
  end

  test "resume_data returns draft_data or empty hash" do
    draft = cv_generations(:draft_generation)
    assert draft.resume_data.is_a?(Hash)

    complete = cv_generations(:completed_generation)
    assert complete.resume_data.is_a?(Hash)
  end

  test "save_draft updates generation correctly" do
    generation = cv_generations(:failed_generation)
    form_data = { "step" => 2, "skills" => [ "Ruby", "Rails" ] }

    generation.save_draft(form_data)
    generation.reload

    assert generation.is_draft
    assert_equal "draft", generation.status
    assert_equal form_data, generation.draft_data
  end

  # ============================================
  # METADATA TESTS
  # ============================================

  test "metadata stores source correctly" do
    generation = cv_generations(:completed_generation)
    assert_equal "job_description", generation.metadata["source"]

    cv_builder_gen = cv_generations(:cv_builder_generation)
    assert_equal "cv_builder", cv_builder_gen.metadata["source"]
  end

  # ============================================
  # ARABIC CONTENT TESTS
  # ============================================

  test "supports Arabic job description" do
    generation = cv_generations(:failed_generation)
    assert generation.job_description.match?(/[\u0600-\u06FF]/)
    assert generation.valid?
  end

  # ============================================
  # STATE TRANSITIONS
  # ============================================

  %w[processing completed].each do |status|
    test "save_draft refuses a #{status} generation and leaves it as it is" do
      generation = create_test_cv_generation(users(:test_user), status: status)

      assert_raises(ActiveRecord::RecordInvalid) { generation.save_draft("job_description" => "x") }

      generation.reload
      assert_equal status, generation.status
      assert_not generation.is_draft
    end
  end

  test "cancel! cancels a processing generation and refunds its credit" do
    generation = create_test_cv_generation(users(:test_user), metadata: { "overage_key" => "key-1" })
    Billing::UsageGate.expects(:refund!).with(users(:test_user), :job_based_generation, key: "key-1").once

    assert generation.cancel!
    assert_equal "cancelled", generation.reload.status
  end

  test "cancel! leaves a finished generation alone and refunds nothing" do
    generation = create_test_cv_generation(users(:test_user), status: "completed", metadata: { "overage_key" => "key-1" })
    Billing::UsageGate.expects(:refund!).never

    assert_not generation.cancel!
    assert_equal "completed", generation.reload.status
  end

  test "fail_stale! fails only processing generations older than the cutoff and refunds them" do
    user = users(:test_user)
    stale = create_test_cv_generation(user, metadata: { "overage_key" => "stale-key" })
    fresh = create_test_cv_generation(user)
    finished = create_test_cv_generation(user, status: "completed")
    cancelled = create_test_cv_generation(user, status: "cancelled")
    CvGeneration.where(id: [ stale.id, finished.id, cancelled.id ]).update_all(updated_at: 2.hours.ago)
    Billing::UsageGate.expects(:refund!).with(user, :job_based_generation, key: "stale-key").once

    assert_equal 1, CvGeneration.fail_stale!(older_than: 30.minutes.ago)

    assert_equal "failed", stale.reload.status
    assert_equal "timed out", stale.metadata["error"]
    assert_equal "processing", fresh.reload.status
    assert_equal "completed", finished.reload.status
    assert_equal "cancelled", cancelled.reload.status
  end

  test "fail_processing! does not overwrite a generation that finished meanwhile" do
    generation = create_test_cv_generation(users(:test_user))
    CvGeneration.where(id: generation.id).update_all(status: "completed")

    assert_not generation.fail_processing!("timed out")
    assert_equal "completed", generation.reload.status
  end

  test "claim_regeneration! lets one regenerate run at a time and expires" do
    generation = create_test_cv_generation(users(:test_user), status: "completed", metadata: { "pdf_generated" => true })

    assert generation.claim_regeneration!
    assert_not generation.claim_regeneration!

    travel CvGeneration::REGENERATE_CLAIM_TTL + 1.minute do
      assert generation.claim_regeneration!
    end

    generation.release_regeneration!
    assert_equal({ "pdf_generated" => true }, generation.reload.metadata)
  end

  test "claim_regeneration! refuses a generation that isn't completed" do
    assert_not create_test_cv_generation(users(:test_user), status: "processing").claim_regeneration!
  end

  test "ai_generated leaves out the CV builder's export rows" do
    user = users(:test_user)
    ai = create_test_cv_generation(user)
    builder = create_test_cv_generation(user, ai_model: "cv_builder")

    assert_includes CvGeneration.ai_generated, ai
    assert_not_includes CvGeneration.ai_generated, builder
  end

  test "without_pdf_data drops the PDF but keeps the other metadata and columns" do
    generation = cv_generations(:completed_generation)
    generation.update_columns(metadata: generation.metadata.merge(
      "pdf_data" => Base64.strict_encode64("%PDF-1.4 fake"), "pdf_generated" => true,
      "pdf_size" => 13, "pdf_filename" => "cv.pdf"
    ))

    listed = CvGeneration.recent.without_pdf_data.find { |g| g.id == generation.id }

    assert_not listed.metadata.key?("pdf_data")
    assert_equal true, listed.metadata["pdf_generated"]
    assert_equal "cv.pdf", listed.metadata["pdf_filename"]
    assert_equal "job_description", listed.metadata["source"]
    assert_equal generation.job_description, listed.job_description
    assert_equal generation.generated_content, listed.generated_content
    assert_equal CvGeneration.where(id: generation.id).count, CvGeneration.where(id: generation.id).without_pdf_data.count(:all)
  end

  test "without_pdf_data records are readonly so a save cannot wipe the PDF" do
    generation = cv_generations(:completed_generation)
    generation.update_columns(metadata: { "pdf_data" => "abc", "pdf_generated" => true })

    listed = CvGeneration.where(id: generation.id).without_pdf_data.first

    assert listed.readonly?
    assert_raises(ActiveRecord::ReadOnlyRecord) { listed.update!(tokens_used: 1) }
    assert_equal "abc", generation.reload.metadata["pdf_data"]
  end

  test "find still loads the full metadata with the PDF" do
    generation = cv_generations(:completed_generation)
    generation.update_columns(metadata: { "pdf_data" => "abc", "pdf_generated" => true })

    assert_equal "abc", CvGeneration.find(generation.id).metadata["pdf_data"]
  end
end
