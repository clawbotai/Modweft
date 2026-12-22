import type { CSSProperties, ReactNode } from "react";
import styles from "./Scrollable.module.scss";

type ScrollableProps = {
  children: ReactNode;
  className?: string;
  viewportClassName?: string;
  contentClassName?: string;
  horizontal?: boolean;
  alwaysShowVertical?: boolean;
  style?: CSSProperties;
};

export function Scrollable({
  children,
  className,
  viewportClassName,
  contentClassName,
  horizontal = false,
  alwaysShowVertical = false,
  style,
}: ScrollableProps) {
  return <div
    className={[
      styles.viewport,
      horizontal ? styles.both : styles.vertical,
      alwaysShowVertical && styles.alwaysY,
      className,
      viewportClassName,
    ].filter(Boolean).join(" ")}
    style={style}
  >
    {contentClassName ? <div className={contentClassName}>{children}</div> : children}
  </div>;
}
