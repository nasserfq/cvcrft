import React, { useEffect, useRef } from "react";
import { mountPdfPages } from "../../lib/pdf_pages";

// Every page of the PDF as a <canvas> (see lib/pdf_pages.js for why).
const PdfPagesPreview = ({ src, title, onLoad, onError, style }) => {
  const pagesRef = useRef(null);
  const onLoadRef = useRef(onLoad);
  const onErrorRef = useRef(onError);

  useEffect(() => {
    onLoadRef.current = onLoad;
    onErrorRef.current = onError;
  }, [onLoad, onError]);

  useEffect(() => {
    const pagesEl = pagesRef.current;
    if (!src || !pagesEl) return undefined;

    return mountPdfPages(pagesEl, src, {
      onLoad: () => onLoadRef.current?.(),
      onError: (error) => onErrorRef.current?.(error),
    });
  }, [src]);

  return (
    <div
      role="region"
      aria-label={title}
      tabIndex={0}
      className="w-full max-w-full overflow-y-auto overscroll-contain p-2"
      style={style}
      data-pdf-preview-src={src}
    >
      <div ref={pagesRef} className="flex flex-col gap-2" />
    </div>
  );
};

export default PdfPagesPreview;
