// esbuild `inject` target: pins the bundled i18next instance to Vietnamese so
// check scripts can keep asserting the original vi strings.
import i18next from "i18next";
import vi from "../../src/i18n/vi.json";

if (!i18next.isInitialized) {
  i18next.init({
    lng: "vi",
    fallbackLng: "vi",
    resources: { vi: { translation: vi } },
    interpolation: { escapeValue: false },
    initAsync: false,
  });
}
