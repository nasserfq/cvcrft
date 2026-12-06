# Redraws the PDF of every completed AI generation from its stored
# generated data, on the same row (no AI call, no new rows). A generation
# whose PDF can't be drawn keeps the one it has. Used by the admin area after
# a template change, and by refresh_if_stale when a PDF is opened.
class CvGenerationPdfRegenerator
  def self.call
    new.call
  end

  # Redraws a completed generation whose PDF was drawn by an older
  # CvGenerator::PdfRenderer::VERSION and returns it reloaded. Returns the
  # generation unchanged when its PDF is current, or when the redraw fails
  # (the old PDF keeps being served). Never raises.
  def self.refresh_if_stale(cv_gen)
    new.refresh_if_stale(cv_gen)
  end

  def call
    cv_generations = CvGeneration.ai_generated
                                 .where(status: "completed")
                                 .where("metadata->>'pdf_generated' = 'true'")

    total = cv_generations.count
    processed = success = failed = 0

    cv_generations.find_each do |cv_gen|
      processed += 1
      if redraw(cv_gen)
        success += 1
      else
        failed += 1
      end

      if processed % 5 == 0
        Rails.logger.info "PDF Regeneration: #{processed}/#{total} processed, #{success} successful, #{failed} failed"
      end
    rescue => e
      failed += 1
      Rails.logger.error "Failed to regenerate PDF for CV ##{cv_gen.id}: #{e.message}"
    end

    Rails.logger.info "PDF regeneration complete: #{success}/#{total} successful, #{failed} failed"

    { total: total, success: success, failed: failed }
  end

  def refresh_if_stale(cv_gen)
    return cv_gen unless stale?(cv_gen)

    redraw(cv_gen) ? cv_gen.reload : cv_gen
  rescue => e
    Rails.logger.error "Failed to refresh stale PDF for CV ##{cv_gen.id}: #{e.message}"
    cv_gen
  end

  private

  # Records loaded with without_pdf_data are readonly and carry no PDF.
  def stale?(cv_gen)
    metadata = cv_gen.metadata
    !cv_gen.readonly? && cv_gen.completed? && cv_gen.ai_model != "cv_builder" &&
      metadata.is_a?(Hash) && metadata["pdf_generated"].to_s == "true" &&
      metadata["pdf_version"] != CvGenerator::PdfRenderer::VERSION
  end

  # Returns whether the new PDF was stored. Rows without generated data or a
  # saved resume have nothing to draw from.
  def redraw(cv_gen)
    generated_data = cv_gen.metadata&.dig("generated_data")
    resume = cv_gen.resume
    return false if generated_data.blank? || resume.nil? || resume.user_id != cv_gen.user_id

    pdf_metadata = CvGenerator::PdfRenderer.new(resume, cv_gen.metadata["ats_template"]).call(generated_data)

    cv_gen.with_lock do
      next false unless cv_gen.completed?

      cv_gen.update_columns(metadata: cv_gen.metadata.except("pdf_error").merge(pdf_metadata), updated_at: Time.current)
    end
  end
end
