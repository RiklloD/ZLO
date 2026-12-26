/**
 * Card / Panel
 *
 * Replaces the old .v2-panel CSS class with a proper React component.
 * All styling is via Tailwind arbitrary values backed by CSS variables so
 * light ↔ dark theme switching is automatic.
 *
 * Props
 *   variant   "default" | "bordered" | "subtle" | "inset"
 *   radius    "sm" | "md" (default) | "lg"
 *   padding   "none" (default) | "sm" | "md" | "lg"
 *   as        element tag, default "div"
 *   className string — layout / spacing additions
 *   children
 */
import type {
  ComponentPropsWithoutRef,
  ElementType,
  ReactNode,
} from "react";

import { cn } from "../utils/cn";
import type { DataAttributes } from "./types";

/* ─── Variant ─────────────────────────────────────────────────────── */
// --v2-card-bg     : solid panel surface
// --v2-card-border : transparent in dark (shadow-only), subtle in light
// --v2-card-shadow : drop shadow in dark, none in light

const VARIANTS = {
  default:
    "bg-[var(--v2-card-bg)] border border-[var(--v2-card-border)] shadow-[var(--v2-card-shadow)]",
  bordered:
    "bg-[var(--v2-card-bg)] border border-[var(--v2-panel-border)] shadow-[var(--v2-card-shadow)]",
  subtle:
    "bg-[var(--v2-surface-soft)] border border-[var(--v2-panel-border)]",
  inset:
    "bg-[var(--v2-surface-muted)] border border-[var(--v2-panel-border)]",
};

/* ─── Radius ──────────────────────────────────────────────────────── */

const RADII = {
  sm: "rounded-[14px]",
  md: "rounded-[1.25rem] md:rounded-[1.5rem]",
  lg: "rounded-[1.5rem]",
};

/* ─── Padding ─────────────────────────────────────────────────────── */

const PADDINGS = {
  none: "",
  sm:   "p-4",
  md:   "p-5",
  lg:   "p-5 md:p-7",
};

type CardOwnProps<T extends ElementType> = {
  as?: T;
  children?: ReactNode;
  className?: string;
  padding?: keyof typeof PADDINGS;
  radius?: keyof typeof RADII;
  variant?: keyof typeof VARIANTS;
};

export type CardProps<T extends ElementType = "div"> = CardOwnProps<T> &
  DataAttributes &
  Omit<ComponentPropsWithoutRef<T>, keyof CardOwnProps<T>>;

/* ─── Card ────────────────────────────────────────────────────────── */

export function Card<T extends ElementType = "div">(props: CardProps<T>) {
  const {
    children,
    className = "",
    variant = "default",
    radius = "md",
    padding = "none",
    as,
    ...rest
  } = props;
  const Element: ElementType = as ?? "div";
  return (
    <Element
      className={cn(
        VARIANTS[variant] ?? VARIANTS.default,
        RADII[radius]    ?? RADII.md,
        PADDINGS[padding] ?? "",
        className
      )}
      {...rest}
    >
      {children}
    </Element>
  );
}
