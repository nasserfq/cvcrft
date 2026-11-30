class AddIndexesForSlowQueries < ActiveRecord::Migration[8.1]
  disable_ddl_transaction!

  def change
    # StaleWorkSweeperJob: CvGeneration.fail_stale! (processing scope) and
    # AiTranslation.fail_stale! (UNFINISHED_STATUSES). The predicates must
    # match the queries exactly for the planner to use these partial indexes.
    add_index :cv_generations, :updated_at, where: "status = 'processing'",
              name: "index_cv_generations_processing_on_updated_at", algorithm: :concurrently
    add_index :ai_translations, :updated_at, where: "status IN ('pending', 'processing')",
              name: "index_ai_translations_unfinished_on_updated_at", algorithm: :concurrently

    # ServiceLevels.status_row (SloCheckJob, /admin/health) and DataRetentionJob.
    add_index :cv_generations, :created_at, name: "index_cv_generations_on_created_at", algorithm: :concurrently
    add_index :ai_translations, :created_at, name: "index_ai_translations_on_created_at", algorithm: :concurrently
    add_index :cv_imports, :created_at, name: "index_cv_imports_on_created_at", algorithm: :concurrently
    add_index :linkedin_imports, :created_at, name: "index_linkedin_imports_on_created_at", algorithm: :concurrently

    # ServiceLevels::COACH_SQL counts user turns since a time.
    add_index :coach_messages, :created_at, where: "role = 'user'",
              name: "index_coach_messages_user_on_created_at", algorithm: :concurrently

    # DataRetentionJob deletes OTP codes older than a day.
    add_index :otp_verifications, :created_at, name: "index_otp_verifications_on_created_at", algorithm: :concurrently

    # FetchPostingsJob deletes postings closed before the retention cutoff.
    add_index :apply_postings, :closed_at, where: "closed_at IS NOT NULL",
              name: "index_apply_postings_closed_on_closed_at", algorithm: :concurrently
  end
end
