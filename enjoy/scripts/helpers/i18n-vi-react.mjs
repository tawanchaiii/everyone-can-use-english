// Same as i18n-vi.mjs, plus hands the instance to react-i18next for useTranslation().
import "./i18n-vi.mjs";
import i18next from "i18next";
import { setI18n } from "react-i18next";

setI18n(i18next);
