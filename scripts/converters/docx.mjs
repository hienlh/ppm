import mammoth from "mammoth";

try {
  const buffer = Buffer.from(await Bun.stdin.arrayBuffer());
  const { value: html, messages } = await mammoth.convertToHtml({ buffer });
  process.stdout.write(JSON.stringify({ html, messages }));
} catch (error) {
  process.stderr.write(error.message);
  process.exitCode = 1;
}
