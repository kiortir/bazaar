// Встраивает иконки из icons/*.svg в index.html между маркерами ICONS.
// Запуск: node build-icons.mjs (после добавления или замены иконок).
import { readFileSync, writeFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const html = join(here, "index.html");
const dir = join(here, "icons");

const symbols = readdirSync(dir)
  .filter((file) => file.endsWith(".svg"))
  .sort()
  .map((file) => {
    const name = file.replace(/\.svg$/, "");
    const inner = readFileSync(join(dir, file), "utf8")
      .replace(/^[\s\S]*?<svg[^>]*>/, "")
      .replace(/<\/svg>\s*$/, "")
      .replace(/<!--.*?-->/g, "");
    return `<symbol id="i-${name}" viewBox="0 0 24 24">${inner}</symbol>`;
  });

const source = readFileSync(html, "utf8");
const before = source.split("<!--ICONS:START-->")[0];
const after = source.split("<!--ICONS:END-->")[1];
if (before === undefined || after === undefined) {
  throw new Error("В index.html нет маркеров <!--ICONS:START--> и <!--ICONS:END-->");
}

const sprite = `<svg xmlns="http://www.w3.org/2000/svg" width="0" height="0" style="position:absolute">${symbols.join("")}</svg>`;
writeFileSync(html, `${before}<!--ICONS:START-->\n${sprite}\n<!--ICONS:END-->${after}`);
console.log(`иконок встроено: ${symbols.length}`);
