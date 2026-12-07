// Pure file-type detection (no DOM) so it's unit-testable under `node --test`.

export const IMAGE_EXT = /\.(png|jpe?g|gif|webp|avif|bmp|ico|svg)$/i;
export const MARKDOWN_EXT = /\.(md|markdown|mdown|mkd|mkdn)$/i;

export const PDF_EXT = /\.pdf$/i;
export const SHEET_EXT = /\.(xlsx|xlsm|xlsb|xls|ods|parquet)$/i;
export const MODEL_EXT = /\.(stl|3mf|obj)$/i;
export const HTML_EXT = /\.(html?|xhtml)$/i;

/** HTML shows as source in-app; this gates "Open in Browser" for the
 *  rendered page. Mirrors `commands::is_html_path`. */
export const isHtmlPath = (path) => HTML_EXT.test(path || "");

/** How a file is shown. `code` is the fallback on purpose: an extension we
 *  don't recognize degrades to source view instead of failing to open. */
export function viewKind(path) {
  const p = path || "";
  if (MARKDOWN_EXT.test(p)) return "markdown";
  if (IMAGE_EXT.test(p)) return "image";
  if (PDF_EXT.test(p)) return "pdf";
  if (SHEET_EXT.test(p)) return "sheet";
  if (MODEL_EXT.test(p)) return "model";
  return "code";
}

// One row per kind, one column per question a call site asks. Adding a view
// type is a row here; it is not an edit at every gate in app.js.
const CAPABILITIES = {
  markdown: {
    editable: true, splitPreview: true, rawToggle: true, annotatable: true,
    retainable: true, exportable: true, ownRenderPath: false, cacheBust: false,
  },
  code: {
    editable: true, splitPreview: false, rawToggle: false, annotatable: false,
    retainable: true, exportable: false, ownRenderPath: false, cacheBust: false,
  },
  image: {
    editable: false, splitPreview: false, rawToggle: false, annotatable: false,
    retainable: false, exportable: false, ownRenderPath: true, cacheBust: true,
  },
  pdf: {
    editable: false, splitPreview: false, rawToggle: false, annotatable: false,
    retainable: false, exportable: false, ownRenderPath: true, cacheBust: true,
  },
  sheet: {
    editable: false, splitPreview: false, rawToggle: false, annotatable: false,
    retainable: true, exportable: true, ownRenderPath: false, cacheBust: false,
  },
  model: {
    editable: false, splitPreview: false, rawToggle: false, annotatable: false,
    retainable: false, exportable: false, ownRenderPath: true, cacheBust: false,
  },
};

function cap(kind, name) {
  const row = CAPABILITIES[kind] || CAPABILITIES.code;
  return row[name] === true;
}

export const isEditable = (kind) => cap(kind, "editable");
export const hasSplitPreview = (kind) => cap(kind, "splitPreview");
export const hasRawToggle = (kind) => cap(kind, "rawToggle");
export const isAnnotatable = (kind) => cap(kind, "annotatable");
export const isRetainable = (kind) => cap(kind, "retainable");
export const isExportable = (kind) => cap(kind, "exportable");
export const rendersFromDisk = (kind) => cap(kind, "ownRenderPath");
export const bustsCacheOnChange = (kind) => cap(kind, "cacheBust");
