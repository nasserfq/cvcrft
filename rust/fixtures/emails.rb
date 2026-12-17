# SeeraEmail as Rails renders it, for the Rust worker's email tests (rust/app/src/worker/email.rs):
#   RAILS_ENV=test bin/rails runner rust/fixtures/emails.rb
# Writes rust/fixtures/emails/<kind>.{subject,html,text} for a fixed code, so a change to the
# templates or the copy (config/locales/emails.*.yml) shows up as a failing Rust test until this
# is run again and the Rust renderer matches it.
dir = File.join(__dir__, "emails")
FileUtils.mkdir_p(dir)
{
  "otp" => SeeraEmail.otp("042917"),
  "welcome" => SeeraEmail.welcome("test_user_7"),
  "notification" => SeeraEmail.notification
}.each do |kind, email|
  File.write(File.join(dir, "#{kind}.subject"), email.subject)
  File.write(File.join(dir, "#{kind}.html"), email.html)
  File.write(File.join(dir, "#{kind}.text"), email.text)
end
