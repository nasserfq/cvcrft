//! `CvGenerationsController#regenerate` with a free use or a credit left (packs/ai_tools): after the gate
//! (`rate_limit_per_user`, `refuse_when_ai_busy`), `claim_regeneration!`, then `regenerate_pdf`:
//! `UsageGate.allow!` (`charge::allow`: a free use, else a credit while billing is on, under
//! `regenerate:<id>:<uuid>`; a failed run refunds the credit), `CvGeneratorJob#perform` runs in the request with the
//! generation's options (`crate::worker::generation::Inline`, the worker's port of the job: the
//! model, the PDF, `ResultPersister#record!`), and `release_regeneration!`. Then the redirect to
//! the generation with "PDF ready", or the error the action's `rescue` shows: the busy text for
//! `AiCircuit::OpenError`, else `Failed to regenerate PDF: <message>`.
//!
//! Rails keeps the run when Rust cannot run the job as Rails does (no Bedrock settings, a changed
//! Ruby file: `Inline::load`). With no Rails behind the front door (`SEERA_ORIGINAL=none`) the
//! model is out of Rust's reach then, so the request gets what Rails answers while its model is
//! unavailable: `refuse_when_ai_busy`'s busy answer, after the rate limit, with nothing claimed
//! or charged. Rails also keeps it when the worker's port would send it back before the model is
//! asked (a résumé the PDF port does not draw, options Ruby reads otherwise, an invalid row): all
//! decided before the rate limit's write. After the model answered, a reply the port would not
//! store as Ruby does (the worker's other Rails cases) gives the free use back, drops the claim
//! and hands the request to Rails, which runs it again: the model is asked twice and the rate
//! limit counts the request twice, as nothing else Rails sees changes.

use std::time::SystemTime;

use axum::response::Response;

use super::super::charge::{self, Charge, Payer};
use super::super::{AiWrites, Refusal, Usage};
use super::{Generation, SWITCH, THROTTLE, claim, html_error, release, unix_now};
use crate::units::writes::Write;
use crate::worker::generation::{InlineEnd, InlineStart};

/// The texts this path prints, checked at start.
pub(in crate::units::ai_writes) const TEXTS: [&str; 2] =
    ["ux_i18n2.cv_generations.show.pdf_ready", "ux_i18n.ai_busy"];

/// `AiCircuit::OpenError`'s class, as the worker's port names it.
const OPEN_ERROR: &str = "AiCircuit::OpenError";

/// `regenerate` for a completed generation of the user's with a résumé, not claimed, and a free
/// use left. `None` (Rails answers) only while nothing is written, or after the free use was given
/// back and the claim dropped.
pub(super) async fn regenerate(
    ai: &AiWrites,
    write: Write,
    payer: &Payer,
    id: i64,
    refusal: Refusal,
    generation: Generation,
) -> Option<Response> {
    let user_id = payer.id;
    let pool = ai.db.primary();
    let log = |why: String| eprintln!("front door: {SWITCH}: {why}");
    let inline = match &ai.inline {
        Ok(inline) => inline,
        Err(why) if crate::units::not_found::no_original() => {
            log(format!(
                "regenerating {id}: the model is out of reach ({why}): busy"
            ));
            return unavailable(ai, write, user_id, refusal).await;
        }
        Err(_) => return None,
    };
    let resume_id = generation.resume_id?;
    let metadata = generation.metadata.unwrap_or_default();
    let start = inline
        .start(pool, id, user_id, resume_id, &metadata)
        .await
        .map_err(|failure| log(format!("regenerating {id}: {}", failure.message)))
        .ok()?;
    let run = match start {
        InlineStart::Rails(why) => {
            log(format!("regenerating {id} in Rails: {why}"));
            return None;
        }
        InlineStart::Ready(run) => Ok(run),
        InlineStart::Raise(failure) => Err(failure),
    };
    let busy = ai.busy("default", SystemTime::now(), SWITCH).await?;
    let Write {
        visit, base_url, ..
    } = write;
    let mut visit = match ai
        .gate(visit, &refusal, &THROTTLE, user_id, &busy, SWITCH)
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    let locale = visit.locale;
    let show = format!("{base_url}/cv_generations/{id}");
    let text = |key: &str| ai.site.views.text(locale, key).unwrap_or_default();
    // `claim_regeneration!`.
    match claim(pool, id, unix_now()).await {
        Err(why) => {
            log(format!("claiming {id}: {why}"));
            return Some(html_error(ai, &visit));
        }
        Ok(false) => {
            visit.set_flash(
                "alert",
                text("ux_i18n2.cv_generations.show.processing_title"),
            );
            return visit.redirect(&ai.site, &show);
        }
        Ok(true) => {}
    }
    // `regenerate_pdf`: from here every error is the action's `rescue`, after the claim is dropped.
    let failed = |message: &str| format!("Failed to regenerate PDF: {message}");
    let usage = Usage::JobBasedGeneration;
    let key = format!("regenerate:{id}:{}", charge::uuid());
    // `refund_generation(charge, charge_key)`, from the action's `rescue`s.
    let refund = |charged: Charge| {
        let key = key.clone();
        async move {
            if let Charge::Credit { .. } = charged
                && let Err(why) = charge::refund(pool, user_id, usage, &key).await
            {
                eprintln!("front door: {SWITCH}: refunding {key}: {why}");
            }
        }
    };
    let alert = match charge::allow(pool, payer, usage, &key, ai.signup_bonus).await {
        Err(why) => Some(failed(&why)),
        // `UsageGate.allow!` :blocked (a completed generation came in since the count).
        Ok(Charge::Blocked) => Some(text("ux_i18n2.cv_generations.job_credits_used")),
        Ok(charged) => {
            let end = match run {
                Ok(run) => inline.finish(pool, *run).await,
                Err(failure) => InlineEnd::Raised(failure),
            };
            match end {
                InlineEnd::Done => None,
                InlineEnd::Raised(failure) if failure.class == OPEN_ERROR => {
                    refund(charged).await;
                    Some(text("ux_i18n.ai_busy"))
                }
                InlineEnd::Raised(failure) => {
                    refund(charged).await;
                    log(format!("Error regenerating PDF: {}", failure.message));
                    Some(failed(&failure.message))
                }
                InlineEnd::Rails(why) => {
                    log(format!(
                        "regenerating {id}: back to Rails after the model: {why}"
                    ));
                    // The use given back (the free count, or the credit refunded), so Rails
                    // takes its own.
                    let back = match charged {
                        Charge::Credit { .. } => {
                            charge::refund(pool, user_id, usage, &key).await.map(|_| ())
                        }
                        _ => give_back(pool, user_id).await,
                    };
                    return match (back, release(pool, id).await) {
                        (Ok(()), Ok(())) => None,
                        (Err(why), _) | (_, Err(why)) => {
                            log(format!("regenerating {id}: {why}"));
                            Some(html_error(ai, &visit))
                        }
                    };
                }
            }
        }
    };
    // `release_regeneration!` (a successful run's `record!` dropped the claim already).
    let alert = match release(pool, id).await {
        Ok(()) => alert,
        Err(why) => Some(alert.unwrap_or_else(|| failed(&why))),
    };
    match alert {
        Some(alert) => visit.set_flash("alert", alert),
        None => visit.set_flash("notice", text("ux_i18n2.cv_generations.show.pdf_ready")),
    }
    visit.redirect(&ai.site, &show)
}

/// `refuse_when_ai_busy` as Rails answers while its model is unavailable: the rate limit counted,
/// then the busy answer (`render_ai_busy`, with `Retry-After`); a rate-limited request gets the
/// rate limit's answer first, as in Rails.
async fn unavailable(
    ai: &AiWrites,
    write: Write,
    user_id: i64,
    refusal: Refusal,
) -> Option<Response> {
    let mut busy = ai.busy("default", SystemTime::now(), SWITCH).await?;
    busy.busy = true;
    let refused = ai
        .gate(write.visit, &refusal, &THROTTLE, user_id, &busy, SWITCH)
        .await?;
    // `gate` lets nothing through a busy breaker.
    refused.err()
}

/// The free use `consume` took, given back (`update_counters` by -1) when Rails runs the request
/// again and takes its own.
pub(super) async fn give_back(pool: &sqlx::PgPool, user_id: i64) -> Result<(), String> {
    sqlx::query(Usage::JobBasedGeneration.increment_sql())
        .bind(-1i32)
        .bind(user_id)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}
