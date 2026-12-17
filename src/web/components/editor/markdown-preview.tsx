/**
 * The editor's rendered view of a Markdown file.
 *
 * A tab opened from a report card (`held`, tab metadata `fromCard`) shows text a manager AI wrote,
 * so it is drawn as the Assistant's content is: raw HTML is shown as text and nothing outside PPM
 * is fetched until a click (an external picture becomes a link; `markdown-external-resources.ts`).
 * Every other Markdown tab keeps the ordinary renderer.
 */
import { lazy, Suspense } from "react";
import { OnboardingRunDocumentPreview } from "@/components/onboarding/onboarding-run-document-preview";

const MarkdownRenderer = lazy(() =>
  import("@/components/shared/markdown-renderer").then((m) => ({ default: m.MarkdownRenderer }))
);

export function MarkdownPreview({ content, held = false, ...context }: {
  content: string;
  /** The text came from a report card: hold back what it would load or render. */
  held?: boolean;
  projectName?: string;
  filePath?: string;
  tabId?: string;
  ready: boolean;
}) {
  return (
    <Suspense fallback={<div className="animate-pulse h-4 bg-muted rounded m-4" />}>
      <OnboardingRunDocumentPreview {...context}>
        <MarkdownRenderer content={content} className="flex-1 overflow-auto p-4" assistantContent={held} rawHtml={!held} />
      </OnboardingRunDocumentPreview>
    </Suspense>
  );
}
