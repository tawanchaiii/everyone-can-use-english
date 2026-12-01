import {
  Dialog,
  DialogTrigger,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
  Input,
  Button,
  Progress,
  toast,
  Switch,
} from "@renderer/components/ui";
import { PlusCircleIcon, LoaderIcon, UploadCloudIcon } from "lucide-react";
import { Segmented } from "@renderer/components/enjoy";
import { t } from "i18next";
import { useState, useContext, useEffect } from "react";
import { AudioFormats, VideoFormats } from "@/constants";
import {
  AppSettingsProviderContext,
  DbProviderContext,
} from "@renderer/context";
import { useNavigate } from "react-router-dom";
import { useFileDrop } from "@renderer/hooks";
import { cn } from "@renderer/lib/utils";

export const MediaAddButton = (props: { type?: "Audio" | "Video" }) => {
  const { type = "Audio" } = props;
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const { addDblistener, removeDbListener } = useContext(DbProviderContext);
  const [uri, setUri] = useState("");
  const [files, setFiles] = useState<string[]>([]);
  const [compressing, setCompressing] = useState(true);
  const [source, setSource] = useState<"local" | "url">("local");
  const [open, setOpen] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [createdCount, setCreatedCount] = useState(0);

  const navigate = useNavigate();

  // Files dropped anywhere while the dialog is open, filtered like the file picker.
  const formats = type === "Audio" ? AudioFormats : VideoFormats;
  const dragging = useFileDrop(open && !submitting, (paths) => {
    const extension = (path: string) => path.split(".").pop()?.toLowerCase() ?? "";
    const accepted = paths.filter((path) => formats.includes(extension(path)));
    const rejected = paths.filter((path) => !accepted.includes(path));
    if (rejected.length) {
      toast.error(
        t(`models.${type.toLowerCase()}.fileNotSupported`, {
          file: rejected.map((path) => path.split(/[\\/]/).pop()).join(", "),
        })
      );
    }
    if (!accepted.length) return;
    setSource("local");
    setFiles(accepted);
    setUri(accepted[0]);
  });

  const handleOpen = (value: boolean) => {
    if (submitting) {
      setOpen(true);
    } else {
      setOpen(value);
    }
  };

  const handleSubmit = async () => {
    if (!uri) return;
    if (files.length > 50) {
      toast.error(t("resourcesAddInBatchLimitError", { limit: 50 }));
      return;
    }

    setSubmitting(true);

    if (files.length > 1) {
      Promise.allSettled(
        files.map((f) =>
          EnjoyApp[`${type.toLowerCase()}s` as "audios" | "videos"].create(f, {
            compressing,
          })
        )
      )
        .then((results) => {
          const fulfilled = results.filter((r) => r.status === "fulfilled");
          const rejected = results.filter((r) => r.status === "rejected");

          if (fulfilled.length === 0) {
            toast.error(
              t("resourcesAdded", {
                fulfilled: fulfilled.length,
                rejected: rejected.length,
              })
            );
          } else if (rejected.length > 0) {
            toast.warning(
              t("resourcesAdded", {
                fulfilled: fulfilled.length,
                rejected: rejected.length,
                reasons: rejected.map((r: any) => r.reason?.message).join("; "),
              })
            );
          } else {
            toast.success(
              t("resourcesAdded", {
                fulfilled: fulfilled.length,
                rejected: rejected.length,
              })
            );
          }
        })
        .catch((err) => {
          toast.error(err.message);
        })
        .finally(() => {
          setSubmitting(false);
          setOpen(false);
        });
    } else {
      EnjoyApp[`${type.toLowerCase()}s` as "audios" | "videos"]
        .create(uri, { compressing })
        .then((media) => {
          toast.success(t("resourceAdded"));
          // A file added as audio may turn out to be a video (a YouTube link), and the reverse.
          navigate(`/${(media.mediaType || type).toLowerCase()}s/${media.id}`);
        })
        .catch((err) => {
          toast.error(err.message);
        })
        .finally(() => {
          setSubmitting(false);
          setOpen(false);
        });
    }
  };

  const onMediaCreate = (event: CustomEvent) => {
    const { record, action, model } = event.detail || {};
    if (!record) return;
    if (action !== "create") return;
    if (model !== type) return;

    setCreatedCount((count) => count + 1);
  };

  useEffect(() => {
    if (submitting) {
      addDblistener(onMediaCreate);
    }

    return () => {
      removeDbListener(onMediaCreate);
    };
  }, [submitting]);

  return (
    <Dialog open={open} onOpenChange={handleOpen}>
      <DialogTrigger asChild>
        <Button size="sm">
          <PlusCircleIcon className="mr-2 size-4" />
          {t("addResource")}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-w-[560px]">
        <DialogHeader>
          <DialogTitle>{t("addResource")}</DialogTitle>
          <DialogDescription>
            {t("addResourceFromUrlOrLocal")}
          </DialogDescription>
        </DialogHeader>

        <Segmented
          value={source}
          onChange={(value) => setSource(value as "local" | "url")}
          className="self-start"
          options={[
            { value: "local", label: t("localFile") },
            { value: "url", label: "URL" },
          ]}
        />

        {source === "local" ? (
          <button
            type="button"
            disabled={submitting}
            onClick={async () => {
              const selected = await EnjoyApp.dialog.showOpenDialog({
                properties: ["openFile", "multiSelections"],
                filters: [
                  {
                    name: "audio,video",
                    extensions: formats,
                  },
                ],
              });
              if (selected) {
                setFiles(selected);
                setUri(selected[0]);
              }
            }}
            className={cn(
              "w-full rounded-ej-lg border border-dashed border-ej-line2 bg-ej-surface2/40 hover:border-ej-accent hover:bg-ej-accent-soft/40 transition-colors duration-ej py-8 flex flex-col items-center gap-2",
              dragging && "border-ej-accent bg-ej-accent-soft/40"
            )}
          >
            <UploadCloudIcon className="size-7 text-ej-muted" />
            <span className="text-[13px] font-semibold text-ej-ink">
              {t("localFile")}
            </span>
            <span className="text-xs text-ej-muted px-6 text-center break-all">
              {files.length > 1
                ? `${t("selectedFiles")}: ${files.length}`
                : uri || t("addResourceFromUrlOrLocal")}
            </span>
          </button>
        ) : (
          <Input
            placeholder="https://"
            value={uri}
            disabled={submitting}
            onChange={(element) => {
              setUri(element.target.value);
              setFiles([]);
            }}
          />
        )}

        <div className="flex items-center gap-2">
          <Switch
            checked={compressing}
            onCheckedChange={(value) => setCompressing(value)}
          />
          <span className="text-xs text-ej-muted">
            {compressing
              ? t("compressMediaBeforeAdding")
              : t("keepOriginalMedia")}
          </span>
        </div>

        {files.length > 0 && submitting && (
          <div className="flex items-center gap-2">
            <Progress value={(createdCount * 100.0) / files.length} max={100} />
            <span>
              {createdCount}/{files.length}
            </span>
          </div>
        )}

        <DialogFooter>
          <Button
            variant="ghost"
            disabled={submitting}
            onClick={() => {
              setOpen(false);
            }}
          >
            {t("cancel")}
          </Button>
          <Button
            variant="default"
            disabled={(!uri && files.length === 0) || submitting}
            onClick={handleSubmit}
          >
            {submitting && <LoaderIcon className="animate-spin w-4 mr-2" />}
            {t("confirm")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
};
