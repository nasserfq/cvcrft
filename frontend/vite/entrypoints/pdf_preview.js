// <seera-pdf-preview src="/cv_generations/1/view_pdf" label="CV"> draws every
// page of the PDF at `src` as a <canvas> inside itself, in place of an
// <iframe>, which iOS shows as a blank box (see lib/pdf_pages.js).
// pdf.js loads only once an element with a `src` is on the page.
//
// The element is the scroll box: give it a height. A child marked
// `data-pdf-fallback` (keep it `hidden`) is shown if the PDF can't be drawn.
// Fires `pdf-preview:load` and `pdf-preview:error`; `data-state` is
// loading, loaded or error.
import { mountPdfPages } from "../lib/pdf_pages";

const TAG = "seera-pdf-preview";

const STYLE = `
${TAG} { display: block; box-sizing: border-box; overflow-y: auto; overscroll-behavior: contain; background: #fff; padding: 8px; }
${TAG} > [data-pdf-pages] { display: flex; flex-direction: column; gap: 8px; }
`;

class SeeraPdfPreview extends HTMLElement {
  static observedAttributes = ["src", "label"];

  #connected = false;
  #cleanup = null;

  connectedCallback() {
    this.#connected = true;
    if (!this.hasAttribute("role")) this.setAttribute("role", "region");
    if (!this.hasAttribute("tabindex")) this.tabIndex = 0;
    this.#syncLabel();
    this.#mount();
  }

  disconnectedCallback() {
    this.#connected = false;
    this.#unmount();
  }

  attributeChangedCallback(name, oldValue, newValue) {
    if (name === "label") this.#syncLabel();
    if (name === "src" && this.#connected && oldValue !== newValue) this.#mount();
  }

  #syncLabel() {
    const label = this.getAttribute("label");
    if (label) this.setAttribute("aria-label", label);
    else this.removeAttribute("aria-label");
  }

  #fallback() {
    return this.querySelector(":scope > [data-pdf-fallback]");
  }

  #mount() {
    this.#unmount();
    const src = this.getAttribute("src");
    if (!src) return;

    let pages = this.querySelector(":scope > [data-pdf-pages]");
    if (!pages) {
      pages = document.createElement("div");
      pages.setAttribute("data-pdf-pages", "");
      this.prepend(pages);
    }
    pages.hidden = false;
    if (this.#fallback()) this.#fallback().hidden = true;
    this.dataset.state = "loading";

    this.#cleanup = mountPdfPages(pages, src, {
      onLoad: () => {
        this.dataset.state = "loaded";
        this.dispatchEvent(new Event("pdf-preview:load"));
      },
      onError: (error) => {
        this.dataset.state = "error";
        pages.hidden = true;
        if (this.#fallback()) this.#fallback().hidden = false;
        this.dispatchEvent(new CustomEvent("pdf-preview:error", { detail: { error } }));
      },
    });
  }

  #unmount() {
    this.#cleanup?.();
    this.#cleanup = null;
  }
}

if (!customElements.get(TAG)) {
  const style = document.createElement("style");
  style.textContent = STYLE;
  document.head.append(style);
  customElements.define(TAG, SeeraPdfPreview);
}
