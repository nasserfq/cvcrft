import React, { useState, useRef, useCallback, useEffect } from "react";
import { useTranslation } from "react-i18next";
import SidePanel from "./SidePanel";

const POLL_MS = 2000;
// After this the import is still running server-side (the sweeper fails it
// for real if it is lost), so the panel says it is slow and keeps checking.
const PATIENCE_MS = 3 * 60 * 1000;
const SLOW_POLL_MS = 10000;

const CvImportModal = ({ isOpen, onClose, onImportComplete }) => {
  const { t } = useTranslation();
  const [isDragOver, setIsDragOver] = useState(false);
  const [file, setFile] = useState(null);
  const [isUploading, setIsUploading] = useState(false);
  const [isProcessing, setIsProcessing] = useState(false);
  // Processing past PATIENCE_MS: "taking longer" with a "check again" button.
  const [isSlow, setIsSlow] = useState(false);
  const [error, setError] = useState("");
  // Set when the server says a limit was hit and credits can lift it.
  const [upgrade, setUpgrade] = useState(null);
  const [uploadProgress, setUploadProgress] = useState(0);
  const fileInputRef = useRef(null);
  // { token, timer, check, inFlight }: token changes when polling stops, so a
  // late response from an earlier poll is ignored.
  const pollRef = useRef({});

  const handleDragOver = useCallback((e) => {
    e.preventDefault();
    setIsDragOver(true);
  }, []);

  const handleDragLeave = useCallback((e) => {
    e.preventDefault();
    setIsDragOver(false);
  }, []);

  const validateAndSetFile = useCallback(
    (selectedFile) => {
      setError("");

      if (!selectedFile) return;

      if (selectedFile.type !== "application/pdf") {
        setError(t("import.pdf_only_error"));
        return;
      }

      if (selectedFile.size > 10 * 1024 * 1024) {
        setError(t("import.file_too_large"));
        return;
      }

      setFile(selectedFile);
    },
    [t]
  );

  const handleDrop = useCallback(
    (e) => {
      e.preventDefault();
      setIsDragOver(false);
      validateAndSetFile(e.dataTransfer.files[0]);
    },
    [validateAndSetFile]
  );

  const handleFileSelect = useCallback(
    (e) => {
      validateAndSetFile(e.target.files[0]);
    },
    [validateAndSetFile]
  );

  const stopPolling = useCallback(() => {
    clearTimeout(pollRef.current.timer);
    pollRef.current = {};
  }, []);

  useEffect(() => stopPolling, [stopPolling]);

  const startPolling = (statusUrl) => {
    stopPolling();
    const token = {};
    const startedAt = Date.now();
    const poll = { token, timer: null, inFlight: false };

    poll.check = async () => {
      if (pollRef.current.token !== token || poll.inFlight) return;
      clearTimeout(poll.timer);
      poll.inFlight = true;
      let data = null;
      try {
        const response = await fetch(statusUrl, {
          headers: { Accept: "application/json" },
          credentials: "same-origin",
        });
        if (response.ok) data = await response.json();
      } catch (err) {
        console.error("Polling error:", err);
      }
      poll.inFlight = false;
      if (pollRef.current.token !== token) return;

      if (data?.completed) {
        stopPolling();
        setIsProcessing(false);
        setIsSlow(false);
        onImportComplete(data.parsed_data);
        onClose();
        return;
      }
      if (data?.failed) {
        stopPolling();
        setIsProcessing(false);
        setIsSlow(false);
        setError(data.error_message || t("import.processing_failed"));
        return;
      }

      const slow = Date.now() - startedAt > PATIENCE_MS;
      if (slow) setIsSlow(true);
      poll.timer = setTimeout(poll.check, slow ? SLOW_POLL_MS : POLL_MS);
    };

    pollRef.current = poll;
    poll.timer = setTimeout(poll.check, 500);
  };

  const checkAgain = () => pollRef.current.check?.();

  const handleUpload = async () => {
    if (!file) return;

    setIsUploading(true);
    setError("");
    setUploadProgress(0);

    const formData = new FormData();
    formData.append("pdf_file", file);

    try {
      const csrfToken = document
        .querySelector('meta[name="csrf-token"]')
        ?.getAttribute("content");

      const response = await fetch("/cv-import", {
        method: "POST",
        headers: {
          "X-CSRF-Token": csrfToken,
        },
        body: formData,
      });

      const data = await response.json();

      if (!response.ok || !data.success) {
        setError(data.error || t("import.upload_failed"));
        setUpgrade(data.upgrade_url ? { url: data.upgrade_url, label: data.upgrade_label } : null);
        setIsUploading(false);
        return;
      }

      setIsUploading(false);
      setIsProcessing(true);
      setUploadProgress(100);

      setIsSlow(false);
      startPolling(data.status_url);
    } catch (err) {
      console.error("Upload error:", err);
      setError(t("import.connection_error"));
      setIsUploading(false);
    }
  };

  const handleClose = () => {
    stopPolling();
    setFile(null);
    setError("");
    setUpgrade(null);
    setIsUploading(false);
    setIsProcessing(false);
    setIsSlow(false);
    setUploadProgress(0);
    onClose();
  };

  const locked = isUploading || (isProcessing && !isSlow);

  return (
    <SidePanel open={isOpen} onClose={handleClose} labelledBy="cv-import-title" locked={locked} className="gap-5 text-mist">
      <div className="flex items-center justify-between gap-3">
        <h2 id="cv-import-title" className="m-0 text-xl font-semibold text-mist">
          {t("import.title")}
        </h2>
        <button
          type="button"
          onClick={handleClose}
          disabled={locked}
          className="sr-hit glass-soft shrink-0 w-11 h-11 inline-flex items-center justify-center rounded-full text-mist/70 disabled:opacity-50"
          aria-label={t("actions.close")}
        >
          <svg className="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 18L18 6M6 6l12 12" />
          </svg>
        </button>
      </div>

      <div className="p-4 rounded-2xl bg-primary/5 border border-primary/20">
        <div className="flex gap-3">
          <svg className="w-5 h-5 text-primary shrink-0 mt-0.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M13 16h-1v-4h-1m1-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z" />
          </svg>
          <div className="text-sm text-mist/80">
            <p className="font-medium mb-1 text-mist">{t("import.note")}</p>
            <p>{t("import.note_text")}</p>
          </div>
        </div>
      </div>

      {error && (
        <div role="alert" className="p-4 rounded-2xl bg-err/10 border border-err/30">
          <div className="flex gap-3">
            <svg className="w-5 h-5 text-err shrink-0 mt-0.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 8v4m0 4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z" />
            </svg>
            <div className="text-sm text-err">
              <p>{error}</p>
              {upgrade && (
                <a
                  href={upgrade.url}
                  className="mt-2 inline-flex items-center min-h-[44px] font-semibold underline underline-offset-4"
                >
                  {upgrade.label}
                </a>
              )}
            </div>
          </div>
        </div>
      )}

      {!isProcessing && (
        <div
          className={`relative border-2 border-dashed rounded-[20px] p-8 text-center transition-colors duration-300 ${
            isDragOver
              ? "border-primary bg-primary/5"
              : file
              ? "border-ok bg-ok/5"
              : "border-line-2 hover:border-primary hover:bg-primary/5"
          }`}
          onDragOver={handleDragOver}
          onDragLeave={handleDragLeave}
          onDrop={handleDrop}
        >
          <input
            ref={fileInputRef}
            type="file"
            accept=".pdf,application/pdf"
            onChange={handleFileSelect}
            className="hidden"
          />

          {file ? (
            <div className="space-y-3">
              <div className="w-16 h-16 mx-auto rounded-full bg-ok/10 flex items-center justify-center">
                <svg className="w-8 h-8 text-ok" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z" />
                </svg>
              </div>
              <div>
                <p className="font-medium text-mist break-all">{file.name}</p>
                <p className="sr-mono text-sm text-mist/55" dir="ltr">
                  {(file.size / (1024 * 1024)).toFixed(2)} MB
                </p>
              </div>
              <button
                type="button"
                onClick={() => setFile(null)}
                className="sr-btn sr-danger sr-sm"
              >
                {t("import.remove_file")}
              </button>
            </div>
          ) : (
            <div className="space-y-4">
              <div className="w-16 h-16 mx-auto rounded-full bg-primary/10 flex items-center justify-center">
                <svg className="w-8 h-8 text-primary" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M7 16a4 4 0 01-.88-7.903A5 5 0 1115.9 6L16 6a5 5 0 011 9.9M15 13l-3-3m0 0l-3 3m3-3v12" />
                </svg>
              </div>
              <div>
                <p className="font-medium text-mist mb-1">
                  {t("import.drag_drop_pdf")}
                </p>
                <p className="text-sm text-mist/55 mb-3">{t("import.or")}</p>
                <button
                  type="button"
                  onClick={() => fileInputRef.current?.click()}
                  className="sr-btn sr-outline sr-sm gap-2"
                >
                  <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M4 16v1a3 3 0 003 3h10a3 3 0 003-3v-1m-4-8l-4-4m0 0L8 8m4-4v12" />
                  </svg>
                  {t("import.select_file")}
                </button>
              </div>
              <p className="text-xs text-mist/45">{t("import.pdf_only_max")}</p>
            </div>
          )}
        </div>
      )}

      {isProcessing && (
        <div className="text-center py-8">
          <div className="w-16 h-16 mx-auto mb-4 relative">
            <svg className="animate-spin w-16 h-16 text-primary" fill="none" viewBox="0 0 24 24">
              <circle className="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" strokeWidth="4"></circle>
              <path className="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
            </svg>
          </div>
          {isSlow ? (
            <>
              <p className="font-medium text-mist mb-4">{t("import.taking_longer")}</p>
              <button type="button" onClick={checkAgain} className="sr-btn sr-primary sr-sm min-h-[44px]">
                {t("import.check_again")}
              </button>
            </>
          ) : (
            <>
              <p className="font-medium text-mist mb-2">{t("import.analyzing")}</p>
              <p className="text-sm text-mist/55">{t("import.ai_extracting")}</p>
            </>
          )}
        </div>
      )}

      {!isProcessing && (
        <div className="mt-auto flex gap-3 pt-4 border-t border-line">
          <button
            type="button"
            onClick={handleClose}
            disabled={isUploading}
            className="sr-btn sr-outline flex-1 px-4 disabled:opacity-50"
          >
            {t("actions.cancel")}
          </button>
          <button
            type="button"
            onClick={handleUpload}
            disabled={!file || isUploading}
            className="sr-btn sr-primary flex-1 gap-2 px-4 disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {isUploading ? (
              <>
                <svg className="animate-spin w-4 h-4" fill="none" viewBox="0 0 24 24">
                <circle className="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" strokeWidth="4"></circle>
                <path className="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
              </svg>
                {t("import.uploading")}
              </>
            ) : (
              <>
                <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M4 16v1a3 3 0 003 3h10a3 3 0 003-3v-1m-4-8l-4-4m0 0L8 8m4-4v12" />
                </svg>
                {t("import.import_button")}
              </>
            )}
          </button>
        </div>
      )}
    </SidePanel>
  );
};

export default CvImportModal;
