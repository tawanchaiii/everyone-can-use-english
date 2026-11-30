import { forwardRef } from "react";
import type { LucideProps } from "lucide-react";

/**
 * The Hanzi page's icon: the character 字 ("character"), as an SVG so it fits the
 * LucideIcon slots of the sidebar and command palette. A heavier stroke (the active
 * sidebar item) draws a bolder weight.
 */
export const HanziIcon = forwardRef<SVGSVGElement, LucideProps>(
  ({ strokeWidth = 2, size, color, absoluteStrokeWidth, ...props }, ref) => (
    <svg
      ref={ref}
      viewBox="0 0 24 24"
      width={size ?? 24}
      height={size ?? 24}
      fill={color ?? "currentColor"}
      aria-hidden="true"
      {...props}
    >
      <text
        x="12"
        y="12"
        textAnchor="middle"
        dominantBaseline="central"
        fontSize="21"
        fontWeight={Number(strokeWidth) > 2 ? 700 : 500}
        fontFamily="'Noto Sans SC Variable', sans-serif"
      >
        字
      </text>
    </svg>
  )
);
HanziIcon.displayName = "HanziIcon";
