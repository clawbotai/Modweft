import type { ReactNode } from "react";
import { Scrollable } from "../../shared/ui/Scrollable";
import styles from "./VirtualPage.module.scss";

export type VirtualPageSection = {
  key: string;
  estimatedHeight: number;
  content: ReactNode;
};

export function VirtualPage({ title, sections, className, contentClassName }: { title?: ReactNode; sections: VirtualPageSection[]; className?: string; contentClassName?: string }) {
  return <Scrollable
    className={[styles.root, "scroll-shadow-top", className].filter(Boolean).join(" ")}
    contentClassName={[styles.content, contentClassName].filter(Boolean).join(" ")}
  >
    {sections.map((section, index) => <section key={section.key} className={styles.section}>
      {index === 0 && title != null && <div className={styles.title}>{title}</div>}
      {section.content}
    </section>)}
  </Scrollable>;
}
