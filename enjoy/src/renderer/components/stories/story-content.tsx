import { useMemo } from "react";
import nlp from "compromise";
import paragraphs from "compromise-paragraphs";
import { displayableResourceUrl } from "@renderer/lib/retired-resource";
import { parseStoryBlocks } from "../../../lib/story-content";
nlp.plugin(paragraphs);

export const StoryContent = (props: { content: string }) => {
  const { content } = props;

  const renderedBlocks = useMemo(() => {
    if (!content) return [];
    return parseStoryBlocks(content).map((block) => {
      if (block.type === "image") return block;
      const doc = nlp<{
        paragraphs: () => { json: () => { terms: any[]; text: string }[][] };
      }>(block.text);
      return {
        type: "paragraph" as const,
        sentences: doc.paragraphs().json().flat(),
      };
    });
  }, [content]);

  if (!content) return null;

  return (
    <>
      {renderedBlocks.map((block, i: number) => {
        if (block.type === "image") {
          const src = displayableResourceUrl(block.src);
          if (!src) return null;
          return (
            <figure key={`image-${i}`} className="my-5">
              <img
                src={src}
                alt={block.alt}
                loading="lazy"
                referrerPolicy="no-referrer"
                className="mx-auto max-w-full h-auto rounded-ej border border-ej-line"
              />
            </figure>
          );
        }

        return (
          <p key={`paragraph-${i}`} className="">
            {block.sentences.map((sentence, j: number) => (
              <span
                className="sentence select-auto whitespace-normal"
                key={`sentence-${i}-${j}`}
              >
                {sentence.terms.map((term) => (
                  <span key={term.id} className="">
                    {term.pre}
                    {term.text}
                    {term.post}
                  </span>
                ))}
              </span>
            ))}
          </p>
        );
      })}
    </>
  );
};
