# frozen_string_literal: true

# Writes rust/app/src/worker/coach/prompts.json: the text Coach::TurnJob sends that Rust copies
# (rust/README.md, Worker): the agent's instructions per path, the tool specs as RubyLLM renders
# them for Bedrock Converse, Coach::Extract's instructions and schema, Coach::Judge's fallback
# instructions, schema and Jev questions. The Rust worker pins every Ruby file they come from by
# SHA-256 (worker/coach.rs SOURCES), so run this and commit the file whenever one of them changes.
#
#   rust/rails-server --runner rust/fixtures/coach_prompts.rb
out = Rails.root.join("rust/app/src/worker/coach/prompts.json")
instructions = Coach::Chat::PATHS.to_h do |path|
  [ path, Coach::Agent.new(Coach::Chat.new(path:)).instructions ]
end
# Dummy keys: render sends nothing.
RubyLLM.configure do |c|
  c.bedrock_api_key ||= "AKIDPROMPTS"
  c.bedrock_secret_key ||= "not-a-secret"
  c.bedrock_region ||= "us-east-1"
end
chat = Coach::Chat.new(path: "scratch")
tool_config = Coach::Llm.chat.with_tools(*Coach::Agent::TOOLS.map { |tool| tool.new(chat) })
                        .tap { |llm| llm.add_message(role: :user, content: "x") }.render[:toolConfig]
judge = Coach::Judge
fallback_instructions = <<~TEXT.squish
  #{judge::NEXT_STEP} Then score every section from 0 (#{judge::LEVELS.first}) to 1 (#{judge::LEVELS.last}).
TEXT
render = ->(schema) { { "name" => schema[:name].to_s, "schema" => JSON.parse(JSON.generate(schema[:schema])) } }
data = {
  "judge_model" => Coach::Llm::JUDGE_MODEL,
  "instructions" => instructions,
  "tool_config" => JSON.parse(tool_config.to_json),
  "extract_instructions" => Coach::Extract::INSTRUCTIONS,
  "extract_schema" => render.call(Coach::Draft.json_schema),
  "max_text_chars" => LinkedinPdfParserService::MAX_TEXT_CHARS,
  "judge_instructions" => fallback_instructions,
  "judge_schema" => render.call(judge.schema),
  "judge_questions" => JSON.parse(judge.questions.transform_values { |q| RubyLLM::Protocols::SystemOne::Judgments.render_question(RubyLLM::Judge::Question.from_h(:x, q)) }.to_json),
  "sections" => Coach::Draft::SECTIONS, "header" => Coach::Draft::HEADER, "levels" => judge::LEVELS,
  "fields" => ResumeBuilder::PublicApi::FIELDS, "required" => ResumeBuilder::PublicApi::REQUIRED,
  "ask_field_types" => Coach::Tools::AskFields::TYPES,
  "flush_every" => Coach::TurnJob::FLUSH_EVERY, "daily_limit" => Coach::DAILY_LIMIT
}
File.write(out, "#{JSON.pretty_generate(data)}\n")
puts "wrote #{out}"
