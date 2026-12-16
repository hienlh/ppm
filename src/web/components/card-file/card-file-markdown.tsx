/**
 * Markdown for a card attachment, drawn inert. An attachment is text a manager AI wrote, and the
 * viewer may only read the card-file routes, so this is NOT the chat's renderer: that one finds file
 * paths in plain text and in inline code and asks the server about them (`/api/fs/locate`), opens a
 * clicked file link in an editor tab (`/api/fs/stat`) and loads local images through the file doors.
 * None of that exists here.
 *
 * What is left is plain Markdown (GitHub flavour): headings, lists, tables, emphasis, code as text.
 * Raw HTML is shown as text, never parsed. A link is live only when it is an http(s) address, and
 * then it opens in a new tab and nowhere else; any other target (a file path, `javascript:`, `data:`)
 * is just its text. A picture is never loaded, only named.
 */
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";

const WEB_URL = /^https?:\/\//i;
const remarkPlugins = [[remarkGfm, { singleTilde: false }]] as never;

/** Only a web address survives; everything else becomes "" so no component sees it. */
const webUrlOnly = (url: string): string => (WEB_URL.test(url) ? url : "");

function InertLink({ href, children }: { href?: string; children?: React.ReactNode }) {
  if (!href || !WEB_URL.test(href)) return <span>{children}</span>;
  return <a href={href} target="_blank" rel="noopener noreferrer">{children}</a>;
}

function InertImage({ alt }: { alt?: string }) {
  return <span className="md-blocked-resource" data-card-file-image="">Image: {alt || "(no description)"}</span>;
}

const components = { a: InertLink, img: InertImage };

export function CardFileMarkdown({ content }: { content: string }) {
  return (
    <div className="markdown-content prose-sm [contain:paint]" data-card-file-markdown="">
      <ReactMarkdown remarkPlugins={remarkPlugins} urlTransform={webUrlOnly} components={components}>{content}</ReactMarkdown>
    </div>
  );
}
