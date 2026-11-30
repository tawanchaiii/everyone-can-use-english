import { t } from "i18next";
import { useContext, useState } from "react";
import { ExternalLinkIcon } from "lucide-react";
import {
  Button,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@renderer/components/ui";
import { AppSettingsProviderContext } from "@renderer/context";

type LicenseEntry = {
  name: string;
  sourceUrl: string;
  license: string;
  // Bundled text, relative to the renderer root (copied from assets/).
  textPath: string;
};

// One entry per bundled third-party data source; later features append here.
export const LICENSES: LicenseEntry[] = [
  {
    name: "complete-hsk-vocabulary",
    sourceUrl: "https://github.com/drkameleon/complete-hsk-vocabulary",
    license: "MIT",
    textPath: "./assets/licenses/complete-hsk-vocabulary.txt",
  },
  {
    name: "hanzi-writer-data (Make Me a Hanzi, Arphic fonts)",
    sourceUrl: "https://github.com/chanind/hanzi-writer-data",
    license: "Arphic Public License",
    textPath: "./assets/hanzi/ARPHICPL.TXT",
  },
  {
    name: "hanzi-writer",
    sourceUrl: "https://github.com/chanind/hanzi-writer",
    license: "MIT",
    textPath: "./assets/licenses/hanzi-writer.txt",
  },
];

export const Licenses = () => {
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const [open, setOpen] = useState<LicenseEntry | null>(null);
  const [text, setText] = useState("");

  const show = async (entry: LicenseEntry) => {
    setText("");
    setOpen(entry);
    try {
      const res = await fetch(entry.textPath);
      if (!res.ok) throw new Error(String(res.status));
      setText(await res.text());
    } catch {
      setText(t("licenseLoadFailed"));
    }
  };

  return (
    <div className="mt-8 w-full max-w-[420px] text-left">
      <div className="mb-2 text-xs font-semibold text-ej-ink">
        {t("licenses")}
      </div>
      <ul className="divide-y divide-ej-line text-xs">
        {LICENSES.map((entry) => (
          <li key={entry.name} className="flex items-center gap-2 py-2">
            <div className="min-w-0 flex-1">
              <button
                type="button"
                className="inline-flex items-center gap-1 text-ej-accent hover:text-ej-accent-ink"
                onClick={() => EnjoyApp.shell.openExternal(entry.sourceUrl)}
              >
                {entry.name}
                <ExternalLinkIcon className="size-3" />
              </button>
              <div className="text-ej-muted">{entry.license}</div>
            </div>
            <Button variant="outline" size="sm" onClick={() => show(entry)}>
              {t("viewLicense")}
            </Button>
          </li>
        ))}
      </ul>

      <Dialog open={!!open} onOpenChange={(o) => !o && setOpen(null)}>
        <DialogContent className="max-w-2xl">
          <DialogHeader>
            <DialogTitle>{open?.license}</DialogTitle>
          </DialogHeader>
          <pre className="max-h-[60vh] overflow-auto whitespace-pre-wrap text-xs">
            {text}
          </pre>
        </DialogContent>
      </Dialog>
    </div>
  );
};
