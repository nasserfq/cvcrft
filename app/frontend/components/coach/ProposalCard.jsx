import React, { useState } from "react";
import { useTranslation } from "react-i18next";

const label = "text-[11px] font-semibold uppercase tracking-wide";
// Before: struck through in a quiet well. After: the green "ok" tint.
const before = { background: "var(--sr-bg-2)", color: "var(--sr-ink-3)" };
const struck = { textDecoration: "line-through", textDecorationColor: "color-mix(in srgb, var(--sr-err) 50%, transparent)" };
const after = {
  background: "color-mix(in srgb, var(--sr-ok) 8%, transparent)",
  border: "1px solid color-mix(in srgb, var(--sr-ok) 22%, transparent)",
};

// Responsibilities are a list; the summary is one string.
function Value({ value }) {
  if (Array.isArray(value)) {
    return (
      <ul className="m-0 ps-5 list-disc">
        {value.map((line, i) => <li key={i}>{line}</li>)}
      </ul>
    );
  }
  return <p className="m-0 whitespace-pre-wrap">{value || "—"}</p>;
}

// One rewrite the coach suggested; Accept writes it into the draft, Reject drops it.
export default function ProposalCard({ proposal, acceptUrl, rejectUrl, onSettled }) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);

  const settle = async (url) => {
    setBusy(true);
    try {
      const response = await fetch(url, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-CSRF-Token": document.querySelector('meta[name="csrf-token"]')?.getAttribute("content"),
        },
        body: JSON.stringify({ proposal_id: proposal.id }),
      });
      // 404/422 mean the server already dropped it, so the card goes either way.
      onSettled(proposal.id, response.ok);
    } catch {
      setBusy(false);
      onSettled(null, false);
    }
  };

  return (
    <li
      className="sr-up rounded-[20px] p-4 flex flex-col gap-3 text-[14px]"
      style={{ background: "var(--sr-surface)", border: "1px solid rgb(11 127 72 / 0.3)" }}
    >
      <div dir="auto" className="grid gap-2.5 sm:grid-cols-2">
        <div className="flex flex-col gap-1 rounded-[14px] p-3" style={before}>
          <span className={label}>{t("coach.proposal.before")}</span>
          <div style={struck}><Value value={proposal.before} /></div>
        </div>
        <div className="flex flex-col gap-1 rounded-[14px] p-3" style={after}>
          <span className={label} style={{ color: "var(--sr-main-text)" }}>{t("coach.proposal.after")}</span>
          <Value value={proposal.after} />
        </div>
      </div>
      <div className="flex flex-wrap gap-2 justify-end">
        <button
          type="button"
          disabled={busy}
          onClick={() => settle(rejectUrl)}
          className="sr-btn sr-outline sr-sm font-semibold cursor-pointer disabled:opacity-50"
        >
          {t("coach.proposal.reject")}
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => settle(acceptUrl)}
          className="sr-btn sr-primary sr-sm font-semibold cursor-pointer disabled:opacity-50"
        >
          {t("coach.proposal.accept")}
        </button>
      </div>
    </li>
  );
}
