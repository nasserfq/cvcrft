# frozen_string_literal: true

# The billing fixtures of the Rust port's recording (rust/README.md, Billing): users billing is on
# for (rust/rails-server names them in BILLING_TESTERS), their ledgers and credit purchases, with
# fixed ids and timestamps, and the requests in rust/inputs/billing.jsonl. seed.rb loads this file
# and calls RustBilling.seed! after its own rows; `seed.rb --billing-inputs FILE` writes the inputs.
#
# Moyasar answers through the recording's HTTP effect sink (MOYASAR_API_URL, bin/rust-record's
# --effect-response lines and rust/fixtures/moyasar/*.json), so every purchase below names the
# invoice whose canned answer it gets.
module RustBilling
  # The emails rust/rails-server puts in BILLING_TESTERS.
  USERS = {
    new: { id: 3_000_000_011, email: "rust-billing-new@example.test", name: "Rust Billing New", locale: "ar",
           password: :ar, credit_balance: 0 },
    en: { id: 3_000_000_012, email: "rust-billing-en@example.test", name: "Rust Billing", locale: "en",
          password: :en, credit_balance: 1234 },
    zero: { id: 3_000_000_013, email: "rust-billing-zero@example.test", name: "Rust Billing Zero", locale: "ar",
            password: :ar, credit_balance: 0 },
    # Asks for another locale than its saved one, which Rails then saves (Rails keeps that visit).
    switch: { id: 3_000_000_014, email: "rust-billing-switch@example.test", name: "Rust Billing Switch", locale: "en",
              password: :en, credit_balance: 0 },
    # Never seen by billing: its first résumé edit page grants the signup bonus (the header's chip).
    edit: { id: 3_000_000_015, email: "rust-billing-edit@example.test", name: "Rust Billing Edit", locale: "en",
            password: :en, credit_balance: 0 }
  }.freeze

  # A résumé each for the edit page's credit chip: a positive balance, zero after the bonus, none yet.
  RESUMES = { en: 3_000_030_001, zero: 3_000_030_002, edit: 3_000_030_003 }.freeze

  # A pending purchase per invoice answer (rust/fixtures/moyasar/<invoice>.json), and one paid.
  PURCHASES = {
    paid: { id: 3_000_010_001, invoice: "inv_rust_paid" },
    expired: { id: 3_000_010_002, invoice: "inv_rust_expired" },
    amount: { id: 3_000_010_003, invoice: "inv_rust_amount" },
    initiated: { id: 3_000_010_004, invoice: "inv_rust_initiated" },
    done: { id: 3_000_010_005, invoice: "inv_rust_done", status: "paid" },
    down: { id: 3_000_010_006, invoice: "inv_rust_down" },
    currency: { id: 3_000_010_007, invoice: "inv_rust_currency" },
    other_id: { id: 3_000_010_008, invoice: "inv_rust_other_id" },
    failed_other: { id: 3_000_010_009, invoice: "inv_rust_failed_other" },
    lower: { id: 3_000_010_010, invoice: "inv_rust_lower" },
    numeric: { id: 3_000_010_011, invoice: "4242" },
    no_invoice: { id: 3_000_010_012, invoice: nil },
    big: { id: 3_000_010_013, invoice: "inv_rust_big", pack: "credits_300" }
  }.freeze

  module_function

  def user_ids
    USERS.values.map { |u| u[:id] }
  end

  def emails
    USERS.values.map { |u| u[:email] }
  end

  def seed!
    database = ActiveRecord::Base.connection.current_database
    abort "#{database}: seed only the recording's database" unless database.match?(/\Acvcraft_rust_record(_\w+)?\z/)

    ActiveRecord::Base.transaction { seed_rows! }
  end

  def seed_rows!
    ids = user_ids
    CreditLedgerEntry.where(user_id: ids).delete_all
    CreditPurchase.where(user_id: ids).delete_all
    Resume.where(id: RESUMES.values).or(Resume.where(user_id: ids)).delete_all
    User.where(id: ids).delete_all
    USERS.each_value do |user|
      User.insert!(user.except(:password).merge(encrypted_password: RustSeed::PASSWORDS.fetch(user[:password]),
                                                created_at: RustSeed.at(0), updated_at: RustSeed.at(0)))
    end

    Resume.insert_all!(RESUMES.map.with_index do |(key, id), i|
      RustSeed.resume(id, USERS.fetch(key)[:id], complete_name: "Billing #{key}",
                      created_at: RustSeed.at(400 + i), updated_at: RustSeed.at(400 + i))
    end)

    en, zero = USERS[:en][:id], USERS[:zero][:id]
    reasons = %w[signup_bonus purchase coupon coach_message refund admin_adjustment overage_summary_translation
                 overage_jobs_translation overage_job_based_generation overage_document_ai overage_job_application]
    # 22 rows: the page lists the newest 20, the two at the same minute by id.
    rows = 22.times.map do |i|
      reason = reasons[i % reasons.size]
      amount = reason.start_with?("overage", "coach") ? -(i % 3 + 1) : (i + 1) * 10
      { id: 3_000_020_001 + i, user_id: en, amount: amount, balance_after: 1000 + i, reason: reason,
        idempotency_key: "rust-seed:#{en}:#{i}", metadata: {},
        created_at: RustSeed.at(100 + (i == 21 ? 20 : i)), updated_at: RustSeed.at(100 + i) }
    end
    rows << { id: 3_000_020_101, user_id: zero, amount: 10, balance_after: 10, reason: "signup_bonus",
              idempotency_key: "signup_bonus:#{zero}", metadata: {}, created_at: RustSeed.at(200), updated_at: RustSeed.at(200) }
    rows << { id: 3_000_020_102, user_id: zero, amount: -10, balance_after: 0, reason: "overage_document_ai",
              idempotency_key: "rust-seed:#{zero}:spent", metadata: { "kind" => "document_ai" },
              created_at: RustSeed.at(201), updated_at: RustSeed.at(201) }
    CreditLedgerEntry.insert_all!(rows)

    CreditPurchase.insert_all!(PURCHASES.values.map do |purchase|
      pack = purchase.fetch(:pack, "credits_100")
      { id: purchase[:id], user_id: en, pack: pack, credits: Billing::PACKS.dig(pack, :credits),
        amount_halalas: Billing::PACKS.dig(pack, :amount_halalas), currency: "SAR",
        status: purchase.fetch(:status, "pending"), moyasar_invoice_id: purchase[:invoice],
        checkout_url: purchase[:invoice] && "https://checkout.moyasar.com/invoices/#{purchase[:invoice]}",
        paid_at: purchase[:status] == "paid" ? RustSeed.at(300) : nil, created_at: RustSeed.at(300), updated_at: RustSeed.at(300) }
    end)
  end

  def signed_in(key, **extra)
    user = USERS.fetch(key)
    password = RustSeed::PASSWORDS.fetch(user[:password])
    data = { "session_id" => Digest::MD5.hexdigest("rust-billing-#{key}"),
             "warden.user.user.key" => [ [ user[:id] ], password[0, 29] ],
             "_csrf_token" => Base64.urlsafe_encode64(Digest::SHA256.digest("rust-billing-#{key}"), padding: false) }
    RustSeed.session_cookie(data.merge(extra))
  end

  def inputs
    cases = []
    add = lambda do |name, path, cookie: nil, method: "GET", headers: {}, body: nil|
      headers = headers.merge("Cookie" => cookie) if cookie
      request = { "name" => name, "method" => method, "path" => path }
      request["headers"] = headers unless headers.empty?
      request["body"] = body if body
      cases << request
    end
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    ar, en = RustSeed.signed_in(:ar), RustSeed.signed_in(:en, csrf: false)
    fresh, billing, zero = signed_in(:new), signed_in(:en), signed_in(:zero)

    # GET /credits: billing off for the user (Rails' 404), then on.
    add.("credits-off-ar", "/credits", cookie: ar, headers: page)
    add.("credits-off-en", "/credits", cookie: "locale=en; #{en}", headers: page)
    add.("credits-off-head", "/credits", cookie: ar, method: "HEAD")
    add.("credits-first-visit", "/credits", cookie: fresh, headers: page) # grants the signup bonus
    add.("credits-second-visit", "/credits", cookie: "#{fresh}; locale=ar", headers: page)
    add.("credits-en", "/credits", cookie: "locale=en; #{billing}", headers: page)
    add.("credits-en-no-locale-cookie", "/credits", cookie: billing, headers: page)
    add.("credits-zero", "/credits", cookie: "#{zero}; locale=ar", headers: page)
    add.("credits-head", "/credits", cookie: "#{zero}; locale=ar", method: "HEAD")
    add.("credits-no-csrf-token", "/credits", cookie: "locale=en; #{RustSeed.session_cookie(
      'session_id' => Digest::MD5.hexdigest('rust-billing-no-csrf'),
      'warden.user.user.key' => [ [ USERS[:en][:id] ], RustSeed::PASSWORDS[:en][0, 29] ]
    )}", headers: page)
    # Rails keeps these.
    add.("credits-signed-out", "/credits", headers: page)
    # Rails finds nobody signed in without a session_id, and redirects to the login page.
    add.("credits-no-session-id", "/credits", cookie: "locale=en; #{RustSeed.session_cookie(
      'warden.user.user.key' => [ [ USERS[:en][:id] ], RustSeed::PASSWORDS[:en][0, 29] ]
    )}", headers: page)
    add.("credits-locale-param", "/credits?locale=ar", cookie: signed_in(:switch), headers: page) # saves the locale
    add.("credits-flash", "/credits",
         cookie: "locale=en; #{signed_in(:en, 'flash' => { 'discard' => [], 'flashes' => { 'notice' => 'Paid' } })}",
         headers: page)
    # No JSON case: Rails' MissingExactTemplate (406) goes to PostHog's exception capture, whose
    # background send lands in a random later case's effects.
    add.("credits-query", "/credits?page=2", cookie: "locale=en; #{billing}", headers: page)
    RustSeed::BROWSERS.each do |name, agent|
      add.("credits-#{name}", "/credits", cookie: "locale=en; #{billing}", headers: page.merge("User-Agent" => agent))
    end

    # The résumé edit page's credit chip for billing testers.
    edit = ->(key) { "/resumes/#{RESUMES.fetch(key)}/edit" }
    add.("credits-resume-edit-en", edit.(:en), cookie: "locale=en; #{billing}", headers: page)
    add.("credits-resume-edit-zero", edit.(:zero), cookie: "#{zero}; locale=ar", headers: page)
    # Rails' 404 before the header: no bonus yet.
    add.("credits-resume-edit-not-mine", edit.(:en), cookie: "locale=en; #{signed_in(:edit)}", headers: page)
    add.("credits-resume-edit-first", edit.(:edit), cookie: "locale=en; #{signed_in(:edit)}", headers: page) # grants the bonus
    add.("credits-resume-edit-again", edit.(:edit), cookie: "locale=en; #{signed_in(:edit)}", headers: page)

    callback_cases(add)
    cases
  end

  # Moyasar's callback (Rails answers; Rust checks it in shadow, units/moyasar_callback.rs): each
  # purchase's invoice gets its rust/fixtures/moyasar/ answer from the HTTP effect sink.
  def callback_cases(add)
    path = "/credits/moyasar/callback"
    json = { "Content-Type" => "application/json", "Accept" => "*/*", "User-Agent" => "Moyasar" }
    post = ->(name, body, headers: json, query: "") { add.(name, "#{path}#{query}", method: "POST", headers: headers, body: body) }
    post.("callback-paid", '{"id":"inv_rust_paid","status":"paid"}')
    post.("callback-paid-again", '{"id":"inv_rust_paid","status":"paid"}')
    post.("callback-expired", '{"id":"inv_rust_expired","status":"expired"}')
    post.("callback-expired-again", "", headers: json.except("Content-Type"), query: "?id=inv_rust_expired")
    post.("callback-amount", '{"id":"inv_rust_amount"}')
    post.("callback-initiated", '{"id":"inv_rust_initiated"}')
    post.("callback-done", '{"id":"inv_rust_done"}')
    post.("callback-down", '{"id":"inv_rust_down"}')
    post.("callback-currency", '{"id":"inv_rust_currency"}')
    post.("callback-other-id", '{"id":"inv_rust_other_id"}')
    post.("callback-failed-other", '{"id":"inv_rust_failed_other"}')
    post.("callback-lower", '{"id":"inv_rust_lower"}')
    post.("callback-webhook-numeric", '{"type":"payment_paid","data":{"invoice_id":4242,"id":"pay_rust_1"}}')
    post.("callback-form", "id=inv_rust_big&status=paid",
          headers: json.merge("Content-Type" => "application/x-www-form-urlencoded"))
    post.("callback-no-invoice-id", '{"id":""}')
    post.("callback-unknown", '{"id":"inv_nobody"}')
    post.("callback-array", '{"id":["inv_rust_initiated"],"data":"x"}')
    post.("callback-empty", "{}")
    add.("callback-get", path, headers: { "Accept" => "*/*" })
  end
end
