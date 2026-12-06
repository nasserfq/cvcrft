import React, { useEffect, useRef } from "react";

// Renders every page of a PDF to <canvas> with pdf.js. iOS WebKit shows an
// inline PDF in an <iframe> as a blank box (or page 1 only), so the CV preview
// draws the pages itself and looks the same on every device.
// pdf.js (and its worker) load only when this component mounts. The legacy
// build keeps older iOS Safari versions working.
const loadPdfjs = async () => {
  const [pdfjs, worker] = await Promise.all([
    import("pdfjs-dist/legacy/build/pdf.mjs"),
    import("pdfjs-dist/legacy/build/pdf.worker.min.mjs?worker&url"),
  ]);
  pdfjs.GlobalWorkerOptions.workerSrc = worker.default;
  return pdfjs;
};

const MAX_PIXEL_RATIO = 2;
const RESIZE_DEBOUNCE_MS = 150;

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

    const controller = new AbortController();
    let disposed = false;
    let loadingTask = null;
    let pdfDoc = null;
    let renderTasks = [];
    let renderRun = 0;
    let renderedWidth = 0;
    let resizeTimer = null;
    let resizeObserver = null;

    const cancelRenders = () => {
      renderTasks.forEach((task) => task.cancel());
      renderTasks = [];
    };

    const availableWidth = () => Math.floor(pagesEl.clientWidth);

    // Draws each page into a fresh canvas, then swaps it in, so a re-render
    // on resize never shows an empty page.
    const renderPages = async () => {
      if (!pdfDoc || disposed) return;
      const width = availableWidth();
      if (width <= 0) return;

      cancelRenders();
      const run = ++renderRun;
      renderedWidth = width;
      const pixelRatio = Math.min(window.devicePixelRatio || 1, MAX_PIXEL_RATIO);

      for (let pageNumber = 1; pageNumber <= pdfDoc.numPages; pageNumber += 1) {
        const page = await pdfDoc.getPage(pageNumber);
        if (disposed || run !== renderRun) return;

        const cssScale = width / page.getViewport({ scale: 1 }).width;
        const viewport = page.getViewport({ scale: cssScale * pixelRatio });
        const canvas = document.createElement("canvas");
        canvas.width = Math.floor(viewport.width);
        canvas.height = Math.floor(viewport.height);
        canvas.setAttribute("aria-hidden", "true");
        canvas.className = "block w-full h-auto bg-white shadow-sm";

        const task = page.render({ canvasContext: canvas.getContext("2d"), viewport });
        renderTasks.push(task);
        await task.promise;
        renderTasks = renderTasks.filter((pending) => pending !== task);
        if (disposed || run !== renderRun) return;

        const existing = pagesEl.children[pageNumber - 1];
        if (existing) {
          pagesEl.replaceChild(canvas, existing);
        } else {
          pagesEl.appendChild(canvas);
        }
      }

      while (pagesEl.children.length > pdfDoc.numPages) {
        pagesEl.removeChild(pagesEl.lastChild);
      }
    };

    const isCancellation = (error) =>
      error?.name === "AbortError" || error?.name === "RenderingCancelledException";

    const load = async () => {
      try {
        const response = await fetch(src, {
          credentials: "same-origin",
          signal: controller.signal,
        });
        if (!response.ok) {
          const body = await response.text();
          throw new Error(body || `HTTP ${response.status}`);
        }
        const data = new Uint8Array(await response.arrayBuffer());
        const pdfjs = await loadPdfjs();
        if (disposed) return;

        // No eval: the CSP has no 'unsafe-eval'.
        loadingTask = pdfjs.getDocument({ data, isEvalSupported: false });
        pdfDoc = await loadingTask.promise;
        if (disposed) return;

        await renderPages();
        if (disposed) return;
        onLoadRef.current?.();

        resizeObserver = new ResizeObserver(() => {
          clearTimeout(resizeTimer);
          resizeTimer = setTimeout(() => {
            if (Math.abs(availableWidth() - renderedWidth) > 1) {
              renderPages().catch((error) => {
                if (!isCancellation(error)) console.error("PDF preview re-render failed", error);
              });
            }
          }, RESIZE_DEBOUNCE_MS);
        });
        resizeObserver.observe(pagesEl);
      } catch (error) {
        if (disposed || isCancellation(error)) return;
        console.error("PDF preview failed", error);
        onErrorRef.current?.(error);
      }
    };

    load();

    return () => {
      disposed = true;
      controller.abort();
      clearTimeout(resizeTimer);
      resizeObserver?.disconnect();
      cancelRenders();
      loadingTask?.destroy();
      pagesEl.replaceChildren();
    };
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
