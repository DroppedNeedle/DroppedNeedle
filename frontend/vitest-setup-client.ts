/// <reference types="vitest/browser" />
/// <reference types="@vitest/browser-playwright" />

// Spec files run one after another on the same page, so each starts with the storage of a
// new browser rather than what the last one left.
localStorage.clear();
sessionStorage.clear();
