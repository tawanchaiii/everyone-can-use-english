import { useContext, useState } from "react";
import { t } from "i18next";
import { ArrowDownIcon, ArrowUpIcon, MinusCircleIcon } from "lucide-react";
import {
  DropdownMenuCheckboxItem,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  toast,
} from "@renderer/components/ui";
import { AppSettingsProviderContext } from "@renderer/context";
import { collectionErrorMessage } from "./use-collections";

/**
 * The collection entries of a media item's menu: a submenu that ticks the collections
 * holding it, and, inside a collection, move up, move down and remove.
 */
export const CollectionItemMenu = (props: {
  kind: CollectionKind;
  targetId: string;
  collections: CollectionType[];
  /** The collection being viewed, with the item's rank and the list length. */
  active?: { id: string; index: number; count: number } | null;
  onCreate: (targetId: string) => void;
  /** Membership or order changed: counts and the open list are stale. */
  onChanged: () => void;
}) => {
  const { kind, targetId, collections, active, onCreate, onChanged } = props;
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const [member, setMember] = useState<string[]>([]);

  const run = (work: Promise<unknown>) =>
    work.then(onChanged).catch((err) => toast.error(collectionErrorMessage(err)));

  const toggle = (collection: CollectionType, checked: boolean) =>
    run(
      checked
        ? EnjoyApp.collections.addItems(collection.id, [targetId])
        : EnjoyApp.collections.removeItems(collection.id, [targetId])
    ).then(() =>
      setMember((ids) =>
        checked ? [...ids, collection.id] : ids.filter((id) => id !== collection.id)
      )
    );

  return (
    <>
      <DropdownMenuSub
        onOpenChange={(open) =>
          open &&
          EnjoyApp.collections
            .forTarget(kind, targetId)
            .then(setMember)
            .catch((err) => toast.error(collectionErrorMessage(err)))
        }
      >
        <DropdownMenuSubTrigger>{t("collections.addTo")}</DropdownMenuSubTrigger>
        <DropdownMenuSubContent>
          {collections.map((collection) => (
            <DropdownMenuCheckboxItem
              key={collection.id}
              checked={member.includes(collection.id)}
              onSelect={(event) => event.preventDefault()}
              onCheckedChange={(checked) => toggle(collection, checked)}
            >
              {collection.name}
            </DropdownMenuCheckboxItem>
          ))}
          {collections.length > 0 && <DropdownMenuSeparator />}
          <DropdownMenuItem onClick={() => onCreate(targetId)}>
            {t("collections.new")}
          </DropdownMenuItem>
        </DropdownMenuSubContent>
      </DropdownMenuSub>

      {active && (
        <>
          <DropdownMenuItem
            className="gap-2"
            disabled={active.index === 0}
            onClick={() =>
              run(EnjoyApp.collections.moveItem(active.id, targetId, active.index - 1))
            }
          >
            <ArrowUpIcon className="size-4" />
            {t("collections.moveUp")}
          </DropdownMenuItem>
          <DropdownMenuItem
            className="gap-2"
            disabled={active.index >= active.count - 1}
            onClick={() =>
              run(EnjoyApp.collections.moveItem(active.id, targetId, active.index + 1))
            }
          >
            <ArrowDownIcon className="size-4" />
            {t("collections.moveDown")}
          </DropdownMenuItem>
          <DropdownMenuItem
            className="gap-2"
            onClick={() => run(EnjoyApp.collections.removeItems(active.id, [targetId]))}
          >
            <MinusCircleIcon className="size-4" />
            {t("collections.removeFrom")}
          </DropdownMenuItem>
        </>
      )}
    </>
  );
};
