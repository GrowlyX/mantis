// What a CAD program's stickers are drawn with: React, its renderer to static markup and a
// JSX compiler, gathered under one global so the CAD engine can load them as one script.
import * as React from "react";
import { renderToStaticMarkup } from "./node_modules/react-dom/cjs/react-dom-server-legacy.browser.production.js";
import { transform } from "sucrase";

globalThis.__stickers = { React, renderToStaticMarkup, transform };
