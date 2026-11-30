import { useCallback, useContext, useEffect, useState } from "react";
import { t } from "i18next";
import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  toast,
} from "@renderer/components/ui";
import { AppSettingsProviderContext } from "@renderer/context";

const ERROR_CODES = [
  "collection_name_required",
  "collection_name_taken",
  "collection_not_found",
  "collection_target_missing",
  "collection_kind_invalid",
];

/** The stable code in a backend error, as a translated message. */
export const collectionErrorMessage = (error: unknown) => {
  const message = error instanceof Error ? error.message : String(error);
  const code = ERROR_CODES.find((code) => message.includes(code));
  return code ? t(`collections.errors.${code}`) : message;
};

type Naming =
  | { mode: "create"; targetId?: string }
  | { mode: "rename"; collection: CollectionType };

/**
 * The collections of one kind, plus the dialog that names a new or renamed one.
 * The page renders `nameDialog`; menus and the filter call `create` and `rename`.
 */
export const useCollections = (
  kind: CollectionKind,
  options: {
    onCreated: (collection: CollectionType, targetId?: string) => void;
  }
) => {
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const [collections, setCollections] = useState<CollectionType[]>([]);
  const [naming, setNaming] = useState<Naming | null>(null);
  const [name, setName] = useState("");
  const [error, setError] = useState("");

  const reload = useCallback(
    () =>
      EnjoyApp.collections
        .findAll(kind)
        .then(setCollections)
        .catch((err) => toast.error(collectionErrorMessage(err))),
    [EnjoyApp, kind]
  );

  useEffect(() => {
    reload();
  }, [reload]);

  const open = (next: Naming) => {
    setName(next.mode === "rename" ? next.collection.name : "");
    setError("");
    setNaming(next);
  };

  const submit = async () => {
    if (!naming) return;
    try {
      if (naming.mode === "rename") {
        await EnjoyApp.collections.rename(naming.collection.id, name);
      } else {
        const created = await EnjoyApp.collections.create(kind, name);
        if (naming.targetId) {
          await EnjoyApp.collections.addItems(created.id, [naming.targetId]);
        }
        options.onCreated(created, naming.targetId);
      }
      setNaming(null);
      reload();
    } catch (err) {
      setError(collectionErrorMessage(err));
    }
  };

  const nameDialog = (
    <Dialog open={!!naming} onOpenChange={(value) => !value && setNaming(null)}>
      <DialogContent className="max-w-[420px]">
        <DialogHeader>
          <DialogTitle>
            {naming?.mode === "rename"
              ? t("collections.rename")
              : t("collections.create")}
          </DialogTitle>
          <DialogDescription className="sr-only">
            {t("collections.name")}
          </DialogDescription>
        </DialogHeader>
        <form
          className="grid gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <Input
            autoFocus
            value={name}
            maxLength={255}
            placeholder={t("collections.name")}
            onChange={(event) => {
              setName(event.target.value);
              setError("");
            }}
          />
          {error && <div className="text-sm text-ej-bad">{error}</div>}
          <DialogFooter>
            <Button type="button" variant="secondary" onClick={() => setNaming(null)}>
              {t("cancel")}
            </Button>
            <Button type="submit" disabled={!name.trim()}>
              {t("save")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );

  return {
    collections,
    reload,
    nameDialog,
    create: (targetId?: string) => open({ mode: "create", targetId }),
    rename: (collection: CollectionType) => open({ mode: "rename", collection }),
  };
};
