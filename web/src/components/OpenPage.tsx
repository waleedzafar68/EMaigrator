import { useId, type ReactNode } from "react";
import { useTitle } from "../lib/useTitle";
import { Card, CardContent, CardHeader } from "./ui/card";

/** The frame of a page that needs no session. */
export function OpenPage({ title, children }: { title: string; children: ReactNode }) {
  const id = useId();
  useTitle(title);
  return (
    <main aria-labelledby={id} className="flex min-h-screen items-center justify-center bg-bg p-4 text-fg">
      <Card className="w-full max-w-[400px]">
        <CardHeader>
          <p className="flex items-center gap-2 font-semibold">
            <img src="/logo-tile.svg" alt="" width={32} height={32} className="h-8 w-8" />
            EMaigrator
          </p>
          <h1 id={id} className="text-[length:var(--fs-h2)] font-semibold">{title}</h1>
        </CardHeader>
        <CardContent className="space-y-4">{children}</CardContent>
      </Card>
    </main>
  );
}
