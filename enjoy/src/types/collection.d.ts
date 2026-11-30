type CollectionKind = "Audio" | "Video";

type CollectionType = {
  id: string;
  kind: CollectionKind;
  name: string;
  itemsCount: number;
  createdAt: string;
  updatedAt: string;
};
