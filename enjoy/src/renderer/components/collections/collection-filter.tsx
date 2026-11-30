import { useContext, useState } from "react";
import { t } from "i18next";
import { MoreHorizontalIcon } from "lucide-react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectSeparator,
  SelectTrigger,
  SelectValue,
  toast,
} from "@renderer/components/ui";
import { EJ_CONTROL_CLASS } from "@renderer/components/enjoy";
import { AppSettingsProviderContext } from "@renderer/context";
import { collectionErrorMessage } from "./use-collections";

const ALL = "all";
const NEW = "new";

/** "All items" plus the kind's collections; the chosen one can be renamed or deleted. */
export const CollectionFilter = (props: {
  collections: CollectionType[];
  /** The chosen collection id, or null for the whole library. */
  value: string | null;
  onChange: (id: string | null) => void;
  onCreate: () => void;
  onRename: (collection: CollectionType) => void;
  onDeleted: () => void;
}) => {
  const { collections, value, onChange, onCreate, onRename, onDeleted } = props;
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const [deleting, setDeleting] = useState(false);
  const current = collections.find((collection) => collection.id === value);

  return (
    <>
      <Select
        value={current ? current.id : ALL}
        onValueChange={(next) => {
          if (next === NEW) onCreate();
          else onChange(next === ALL ? null : next);
        }}
      >
        <SelectTrigger className={`${EJ_CONTROL_CLASS} w-[176px]`}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectGroup>
            <SelectItem value={ALL}>{t("collections.allItems")}</SelectItem>
            {collections.map((collection) => (
              <SelectItem key={collection.id} value={collection.id}>
                {collection.name} ({collection.itemsCount})
              </SelectItem>
            ))}
            <SelectSeparator />
            <SelectItem value={NEW}>{t("collections.new")}</SelectItem>
          </SelectGroup>
        </SelectContent>
      </Select>

      {current && (
        <>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <button
                type="button"
                title={t("actions")}
                className="size-7 rounded-lg text-ej-muted hover:bg-ej-surface2 hover:text-ej-ink flex items-center justify-center"
              >
                <MoreHorizontalIcon className="size-4" />
              </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="start">
              <DropdownMenuItem onClick={() => onRename(current)}>
                {t("collections.rename")}
              </DropdownMenuItem>
              <DropdownMenuItem
                className="text-ej-bad focus:text-ej-bad"
                onClick={() => setDeleting(true)}
              >
                {t("collections.delete")}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>

          <AlertDialog open={deleting} onOpenChange={setDeleting}>
            <AlertDialogContent className="max-w-[420px]">
              <AlertDialogHeader>
                <AlertDialogTitle>{t("collections.delete")}</AlertDialogTitle>
                <AlertDialogDescription>
                  <span className="break-all">
                    {t("collections.deleteConfirmation", { name: current.name })}
                  </span>
                </AlertDialogDescription>
              </AlertDialogHeader>
              <AlertDialogFooter>
                <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
                <AlertDialogAction
                  className="bg-ej-bad"
                  onClick={() =>
                    EnjoyApp.collections
                      .destroy(current.id)
                      .then(onDeleted)
                      .catch((err) => toast.error(collectionErrorMessage(err)))
                  }
                >
                  {t("delete")}
                </AlertDialogAction>
              </AlertDialogFooter>
            </AlertDialogContent>
          </AlertDialog>
        </>
      )}
    </>
  );
};
