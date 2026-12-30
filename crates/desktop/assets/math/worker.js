// 无头 QuickJS 环境下运行 MathJax 4.1.0（tex-svg-full + liteDOM + 按需 xypic + dynamic NewCM）。
// 宿主提前注入：
//   - __pumiceLoad(path): 按路径加载并执行本地内置脚本
//   - __pumiceFinish(id, json): 回传单次排版结果或错误
//   - __pumiceReady(ok, error): 初始化完成或失败通知
globalThis.global = globalThis;

if (typeof globalThis.console === "undefined") {
  globalThis.console = {
    log() {},
    warn() {},
    error() {},
    debug() {},
    info() {}
  };
}

if (typeof globalThis.URL === "undefined") {
  globalThis.URL = class URL {
    constructor(input) {
      const text = String(input || "");
      this.href = text;
      const stripped = text.replace(/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//, "");
      const slash = stripped.indexOf("/");
      this.pathname = slash >= 0 ? stripped.slice(slash) : text;
    }
    toString() {
      return this.href;
    }
  };
}

// 标记未知命令的占位色，由 Rust 侧 `rasterize` 映射为当前主题的 `accent.danger`。
const UNDEFINED_SENTINEL = "#fe0102";
// 标记有效公式交叉引用（`\eqref`/`\ref`）的占位色，由 Rust 侧映射为当前主题链接蓝。
const EQ_LINK_SENTINEL = "#0102fe";
const MACRO_DEF_RE = /\\(?:newcommand|renewcommand|providecommand|def|gdef|edef|xdef|let|DeclareMathOperator|newenvironment|renewenvironment)\b/;
const XYPIC_RE = /\\(?:xy(?:matrix|graph|import|pos|box|meta|option|compile)?|newdir|SelectTips|UseTips)\b/;
const DRAWABLE_TAGS = new Set([
  "use",
  "path",
  "rect",
  "line",
  "polygon",
  "polyline",
  "circle",
  "ellipse",
  "text"
]);

// 默认启用的官方 TeX 扩展；
// 明确排除 require（防任意路径加载）、noerrors（保留语法报错）、setoptions（防篡改 maxBuffer）、
// texhtml（非 SVG 节点）、colorv2（避免与 color 冲突）、physics（按需开关）、
// 以及尚无离线字体扩展的 bboldx/bbm/dsfont（\mathbb{1} 由 NewCM double-struck 直接提供）。
const BASE_PACKAGES = [
  "base",
  "ams",
  "newcommand",
  "textmacros",
  "configmacros",
  "action",
  "amscd",
  "bbox",
  "begingroup",
  "boldsymbol",
  "braket",
  "bussproofs",
  "cancel",
  "cases",
  "centernot",
  "color",
  "colortbl",
  "empheq",
  "enclose",
  "extpfeil",
  "gensymb",
  "html",
  "mathtools",
  "mhchem",
  "noundefined",
  "tagformat",
  "textcomp",
  "unicode",
  "units",
  "upgreek",
  "verb"
];

// 对标 Typora 1.14.9 `window.html` 的 iTeX / HTML 风格别名宏。
const ITEX_MACROS = {
  alef: "\\aleph",
  alefsym: "\\aleph",
  Alpha: "\\mathrm{A}",
  and: "\\land",
  ang: "\\angle",
  Beta: "\\mathrm{B}",
  bold: "\\mathbf",
  bull: "\\bullet",
  C: "\\mathbb{C}",
  Chi: "\\mathrm{X}",
  clubs: "\\clubsuit",
  cnums: "\\mathbb{C}",
  Complex: "\\mathbb{C}",
  coppa: "\u03D9",
  Coppa: "\u03D8",
  Dagger: "\\ddagger",
  Digamma: "\u03DC",
  darr: "\\downarrow",
  dArr: "\\Downarrow",
  Darr: "\\Downarrow",
  diamonds: "\\diamondsuit",
  empty: "\\emptyset",
  Epsilon: "\\mathrm{E}",
  Eta: "\\mathrm{H}",
  euro: "\u20AC",
  exist: "\\exists",
  geneuro: "\u20AC",
  geneuronarrow: "\u20AC",
  geneurowide: "\u20AC",
  H: "\\mathbb{H}",
  hAar: "\\Leftrightarrow",
  harr: "\\leftrightarrow",
  Harr: "\\Leftrightarrow",
  hearts: "\\heartsuit",
  image: "\\Im",
  infin: "\\infty",
  Iota: "\\mathrm{I}",
  isin: "\\in",
  Kappa: "\\mathrm{K}",
  koppa: "\u03DF",
  Koppa: "\u03DE",
  lang: "\\langle",
  larr: "\\leftarrow",
  Larr: "\\Leftarrow",
  lArr: "\\Leftarrow",
  lrarr: "\\leftrightarrow",
  Lrarr: "\\Leftrightarrow",
  lrArr: "\\Leftrightarrow",
  Mu: "\\mathrm{M}",
  N: "\\mathbb{N}",
  natnums: "\\mathbb{N}",
  Nu: "\\mathrm{N}",
  O: "\\emptyset",
  officialeuro: "\u20AC",
  Omicron: "\\mathrm{O}",
  or: "\\lor",
  P: "\u00B6",
  pagecolor: ["", 1],
  part: "\\partial",
  plusmn: "\\pm",
  Q: "\\mathbb{Q}",
  R: "\\mathbb{R}",
  rang: "\\rangle",
  rarr: "\\rightarrow",
  Rarr: "\\Rightarrow",
  rArr: "\\Rightarrow",
  real: "\\Re",
  reals: "\\mathbb{R}",
  Reals: "\\mathbb{R}",
  Rho: "\\mathrm{P}",
  sdot: "\\cdot",
  sampi: "\u03E1",
  Sampi: "\u03E0",
  sect: "\\S",
  spades: "\\spadesuit",
  stigma: "\u03DB",
  Stigma: "\u03DA",
  sub: "\\subset",
  sube: "\\subseteq",
  supe: "\\supseteq",
  Tau: "\\mathrm{T}",
  textvisiblespace: "\u2423",
  thetasym: "\\vartheta",
  uarr: "\\uparrow",
  uArr: "\\Uparrow",
  Uarr: "\\Uparrow",
  varcoppa: "\u03D9",
  varstigma: "\u03DB",
  vline: "\\smash{\\large\\lvert}",
  weierp: "\\wp",
  Z: "\\mathbb{Z}",
  Zeta: "\\mathrm{Z}",
  dashint: "\\unicodeInt{x2A0D}",
  ddashint: "\\unicodeInt{x2A0E}",
  ointctrclockwise: "\\unicodeInt{x2233}",
  unicodeInt: [
    "\\mathop{\\vcenter{\\mathchoice{\\huge\\unicode{#1}\\,}{\\unicode{#1}}{\\unicode{#1}}{\\unicode{#1}}}\\,}\\nolimits",
    1
  ],
  varointclockwise: "\\unicodeInt{x2232}"
};

let cjkFamily = "Microsoft YaHei";
let xypicLoaded = false;
let xypicLoading = null;

globalThis.MathJax = {
  loader: {
    paths: {
      mathjax: "/mathjax",
      "mathjax-newcm": "/newcm",
      fonts: "/fonts",
      extensions: "/extensions"
    },
    source: {
      "[tex]/xypic": "/extensions/xypic.js"
    },
    load: ["adaptors/liteDOM"],
    require(file) {
      return Promise.resolve().then(() => __pumiceLoad(file));
    },
    failed(error) {
      __pumiceReady(false, String(error && error.message ? error.message : error));
    }
  },
  // xypic 扩展加载时会访问 options.menuOptions，保留空对象避免空引用。
  options: {},
  tex: {
    packages: BASE_PACKAGES,
    macros: ITEX_MACROS,
    tags: "none",
    useLabelIds: true,
    maxBuffer: 10240,
    noundefined: { color: UNDEFINED_SENTINEL }
  },
  output: {
    font: "mathjax-newcm",
    // 仅未知字形（如 CJK）回退为 `<text>`，ASCII 文本与 `\tag` 编号保持 NewCM 矢量字形（对齐 Typora）。
    mtextInheritFont: false,
    merrorInheritFont: true,
    // GPUI 把一个行内公式作为排版原子，需要完整的单个 SVG。
    linebreaks: { inline: false }
  },
  svg: { fontCache: "local" },
  startup: {
    input: ["tex"],
    output: "svg",
    typeset: false,
    ready() {
      // tex-svg-full 默认注册 browserAdaptor；无头环境替换为 liteDOM 适配器。
      const liteAdaptor = MathJax._.adaptors.liteAdaptor.liteAdaptor;
      MathJax.startup.registerConstructor("browserAdaptor", liteAdaptor);
      // 将 CJK 未知字形作为文本处理，确保在 SVG 输出与本地栅格化中一致呈现。
      const ranges = MathJax._.core.MmlTree.OperatorDictionary.RANGES;
      const starts = new Set([0x2e80, 0x3040, 0xa840, 0x1f800]);
      for (const range of ranges) {
        if (starts.has(range[0])) range[3] = "mtext";
      }
      MathJax.startup.defaultReady();
      MathJax.startup.promise
        .then(() => {
          __pumiceReady(MathJax.version === "4.1.0", "");
        })
        .catch(error => {
          __pumiceReady(false, String(error && error.message ? error.message : error));
        });
    }
  }
};

function ensureXypic() {
  if (xypicLoaded) return Promise.resolve();
  if (!xypicLoading) {
    xypicLoading = MathJax.loader.load("[tex]/xypic").then(() => {
      xypicLoaded = true;
    }).catch(err => {
      xypicLoading = null;
      throw err;
    });
  }
  return xypicLoading;
}

function walk(adaptor, root, visitor) {
  const stack = [root];
  while (stack.length > 0) {
    const node = stack.pop();
    if (!node || adaptor.kind(node) === "#text" || adaptor.kind(node) === "#comment") {
      continue;
    }
    if (visitor(node) === false) return;
    const children = adaptor.childNodes(node);
    if (!children) continue;
    for (let i = children.length - 1; i >= 0; i--) {
      stack.push(children[i]);
    }
  }
}

function findError(adaptor, root) {
  let found = null;
  walk(adaptor, root, node => {
    if (adaptor.hasAttribute(node, "data-mjx-error")) {
      found = adaptor.getAttribute(node, "data-mjx-error");
      return false;
    }
  });
  return found;
}

function findFirst(adaptor, root, predicate) {
  let found = null;
  walk(adaptor, root, node => {
    if (predicate(node)) {
      found = node;
      return false;
    }
  });
  return found;
}

function hasDrawable(adaptor, root) {
  let found = false;
  walk(adaptor, root, node => {
    if (DRAWABLE_TAGS.has(adaptor.kind(node))) {
      found = true;
      return false;
    }
  });
  return found;
}

function parseViewBox(value) {
  if (!value) return null;
  const parts = String(value).trim().split(/[\s,]+/).map(Number);
  if (parts.length !== 4 || parts.some(v => !Number.isFinite(v))) return null;
  return parts;
}

function mulMatrix(m1, m2) {
  return [
    m1[0] * m2[0] + m1[2] * m2[1],
    m1[1] * m2[0] + m1[3] * m2[1],
    m1[0] * m2[2] + m1[2] * m2[3],
    m1[1] * m2[2] + m1[3] * m2[3],
    m1[0] * m2[4] + m1[2] * m2[5] + m1[4],
    m1[1] * m2[4] + m1[3] * m2[5] + m1[5]
  ];
}

function parseTransform(str) {
  let mat = [1, 0, 0, 1, 0, 0];
  if (!str) return mat;
  const re = /(matrix|translate|scale|rotate)\s*\(([^)]*)\)/g;
  let match;
  while ((match = re.exec(str)) !== null) {
    const fn = match[1];
    const args = match[2].trim().split(/[\s,]+/).filter(Boolean).map(Number);
    if (args.some(n => !Number.isFinite(n))) continue;
    let next = null;
    if (fn === "translate" && args.length >= 1) {
      next = [1, 0, 0, 1, args[0], args.length >= 2 ? args[1] : 0];
    } else if (fn === "scale" && args.length >= 1) {
      next = [args[0], 0, 0, args.length >= 2 ? args[1] : args[0], 0, 0];
    } else if (fn === "matrix" && args.length === 6) {
      next = args;
    } else if (fn === "rotate" && args.length >= 1) {
      const rad = (args[0] * Math.PI) / 180;
      const c = Math.cos(rad);
      const s = Math.sin(rad);
      if (args.length >= 3) {
        const cx = args[1];
        const cy = args[2];
        next = mulMatrix(
          mulMatrix([1, 0, 0, 1, cx, cy], [c, s, -s, c, 0, 0]),
          [1, 0, 0, 1, -cx, -cy]
        );
      } else {
        next = [c, s, -s, c, 0, 0];
      }
    }
    if (next) mat = mulMatrix(mat, next);
  }
  return mat;
}

function applyPoint(mat, x, y) {
  return [mat[0] * x + mat[2] * y + mat[4], mat[1] * x + mat[3] * y + mat[5]];
}

function decodeEqLabel(href) {
  if (!href || href.charAt(0) !== "#") return null;
  let decoded;
  try {
    decoded = decodeURIComponent(href.slice(1));
  } catch {
    return null;
  }
  if (!decoded.startsWith("mjx-eqn:")) return null;
  const label = decoded.slice("mjx-eqn:".length);
  return label ? label : null;
}

function findHitboxBounds(adaptor, node, mat) {
  const kind = adaptor.kind(node);
  if (kind === "#text" || kind === "#comment") return null;
  const nextMat = adaptor.hasAttribute(node, "transform")
    ? mulMatrix(mat, parseTransform(adaptor.getAttribute(node, "transform")))
    : mat;
  if (kind === "rect" && adaptor.hasAttribute(node, "data-hitbox")) {
    const x = Number(adaptor.getAttribute(node, "x") || 0);
    const y = Number(adaptor.getAttribute(node, "y") || 0);
    const w = Number(adaptor.getAttribute(node, "width") || 0);
    const h = Number(adaptor.getAttribute(node, "height") || 0);
    if (Number.isFinite(x) && Number.isFinite(y) && w > 0 && h > 0) {
      const pts = [
        applyPoint(nextMat, x, y),
        applyPoint(nextMat, x + w, y),
        applyPoint(nextMat, x, y + h),
        applyPoint(nextMat, x + w, y + h)
      ];
      let minX = pts[0][0];
      let maxX = pts[0][0];
      let minY = pts[0][1];
      let maxY = pts[0][1];
      for (let i = 1; i < pts.length; i++) {
        if (pts[i][0] < minX) minX = pts[i][0];
        if (pts[i][0] > maxX) maxX = pts[i][0];
        if (pts[i][1] < minY) minY = pts[i][1];
        if (pts[i][1] > maxY) maxY = pts[i][1];
      }
      return { minX, minY, maxX, maxY, rectNode: node };
    }
  }
  const children = adaptor.childNodes(node) || [];
  for (let i = 0; i < children.length; i++) {
    const found = findHitboxBounds(adaptor, children[i], nextMat);
    if (found) return found;
  }
  return null;
}

function hasMathJaxRefClass(adaptor, root) {
  let found = false;
  walk(adaptor, root, el => {
    const cls = adaptor.getAttribute(el, "class");
    if (cls && cls.split(/\s+/).includes("MathJax_ref")) {
      found = true;
      return false;
    }
  });
  return found;
}

// 提取 `\eqref` / `\ref` 的归一化点击热区并剥离 `<a>` 包装层，确保输出仅含受信任 SVG 元素。
// 有效引用与悬空引用（`MathJax_ref`）均包裹链接占位色 `<g>` 呈现蓝色；仅有效标签注册 `eq_links` 跳转热区。
function stripAnchorsAndCollectLinks(adaptor, svg, viewBox) {
  const [vx, vy, vw, vh] = viewBox;
  const links = [];
  const toUnwrap = [];
  const toRemove = [];

  function visit(node, mat) {
    const kind = adaptor.kind(node);
    if (kind === "#text" || kind === "#comment") return;
    const nextMat = adaptor.hasAttribute(node, "transform")
      ? mulMatrix(mat, parseTransform(adaptor.getAttribute(node, "transform")))
      : mat;
    if (kind === "a") {
      const href = adaptor.getAttribute(node, "href") || adaptor.getAttribute(node, "xlink:href");
      const label = decodeEqLabel(href);
      const isEqRef = Boolean(label) || hasMathJaxRefClass(adaptor, node);
      if (isEqRef && vw > 0 && vh > 0) {
        const hit = findHitboxBounds(adaptor, node, nextMat);
        if (hit) {
          if (label) {
            const x0 = Math.max(vx, Math.min(vx + vw, hit.minX));
            const x1 = Math.max(vx, Math.min(vx + vw, hit.maxX));
            const y0 = Math.max(vy, Math.min(vy + vh, hit.minY));
            const y1 = Math.max(vy, Math.min(vy + vh, hit.maxY));
            if (x1 > x0 && y1 > y0) {
              links.push({
                label,
                x: (x0 - vx) / vw,
                y: (y0 - vy) / vh,
                w: (x1 - x0) / vw,
                h: (y1 - y0) / vh
              });
            }
          }
          if (hit.rectNode) toRemove.push(hit.rectNode);
        }
      }
      toUnwrap.push({ anchor: node, isEqLink: isEqRef });
    }
    const children = adaptor.childNodes(node) || [];
    for (let i = 0; i < children.length; i++) {
      visit(children[i], nextMat);
    }
  }

  visit(svg, [1, 0, 0, 1, 0, 0]);

  for (let i = 0; i < toRemove.length; i++) {
    const parent = adaptor.parent(toRemove[i]);
    if (parent) adaptor.remove(toRemove[i]);
  }
  // 从内向外展开，避免父级先被移除导致子级失去 parent 引用。
  for (let i = toUnwrap.length - 1; i >= 0; i--) {
    const { anchor, isEqLink } = toUnwrap[i];
    const parent = adaptor.parent(anchor);
    if (!parent) continue;
    const children = (adaptor.childNodes(anchor) || []).slice();
    if (isEqLink && children.length > 0) {
      for (let j = 0; j < children.length; j++) {
        walk(adaptor, children[j], el => {
          if (adaptor.getAttribute(el, "fill") === "currentColor") {
            adaptor.setAttribute(el, "fill", EQ_LINK_SENTINEL);
          }
          if (adaptor.getAttribute(el, "stroke") === "currentColor") {
            adaptor.setAttribute(el, "stroke", EQ_LINK_SENTINEL);
          }
        });
      }
      const colored = adaptor.node(
        "g",
        { fill: EQ_LINK_SENTINEL, stroke: EQ_LINK_SENTINEL },
        children,
        "http://www.w3.org/2000/svg"
      );
      adaptor.insert(colored, anchor);
    } else {
      for (let j = 0; j < children.length; j++) {
        adaptor.insert(children[j], anchor);
      }
    }
    adaptor.remove(anchor);
  }
  return links;
}

function finalizeSvg(adaptor, svg, viewBox) {
  const [, y, width, height] = viewBox;
  adaptor.setAttribute(svg, "xmlns", "http://www.w3.org/2000/svg");
  adaptor.setAttribute(svg, "xmlns:xlink", "http://www.w3.org/1999/xlink");
  adaptor.setAttribute(svg, "viewBox", `${viewBox[0]} ${y} ${width} ${height}`);
  adaptor.setAttribute(svg, "width", String(width));
  adaptor.setAttribute(svg, "height", String(height));
  adaptor.removeAttribute(svg, "style");
  adaptor.removeAttribute(svg, "data-mjx-viewBox");
  let hasText = false;
  const emptyAlignTexts = [];
  walk(adaptor, svg, el => {
    if (adaptor.kind(el) === "text") {
      if (adaptor.hasAttribute(el, "data-id-align") && !adaptor.textContent(el)) {
        emptyAlignTexts.push(el);
        return;
      }
      hasText = true;
      adaptor.setAttribute(el, "font-family", cjkFamily);
    }
  });
  for (let i = 0; i < emptyAlignTexts.length; i++) {
    const parent = adaptor.parent(emptyAlignTexts[i]);
    if (parent) adaptor.remove(emptyAlignTexts[i]);
  }
  return {
    svg: adaptor.serializeXML(svg),
    width,
    ascent: -y,
    descent: y + height,
    hasText
  };
}

function unwrapFlipGroupChildren(adaptor, innerSvg) {
  const children = adaptor.childNodes(innerSvg) || [];
  if (children.length === 1 && adaptor.kind(children[0]) === "g") {
    return (adaptor.childNodes(children[0]) || []).slice();
  }
  return children.slice();
}

function buildStandaloneSvg(adaptor, defsNode, contentNodes) {
  const wrapper = adaptor.node(
    "g",
    {
      stroke: "currentColor",
      fill: "currentColor",
      "stroke-width": "0",
      transform: "scale(1,-1)"
    },
    contentNodes,
    "http://www.w3.org/2000/svg"
  );
  const top = [];
  if (defsNode) top.push(defsNode);
  top.push(wrapper);
  return adaptor.node("svg", {}, top, "http://www.w3.org/2000/svg");
}

function splitTaggedSvg(adaptor, outerSvg) {
  const tableSvg = findFirst(adaptor, outerSvg, el =>
    adaptor.kind(el) === "svg" && adaptor.hasAttribute(el, "data-table")
  );
  const labelsSvg = findFirst(adaptor, outerSvg, el =>
    adaptor.kind(el) === "svg" && adaptor.hasAttribute(el, "data-labels")
  );
  if (!tableSvg || !labelsSvg) return null;

  const outerBox = parseViewBox(adaptor.getAttribute(outerSvg, "data-mjx-viewBox"));
  const tableBox = parseViewBox(adaptor.getAttribute(tableSvg, "viewBox"));
  const labelBox = parseViewBox(adaptor.getAttribute(labelsSvg, "viewBox"));
  if (!tableBox || !labelBox) return null;

  // MathJax 4 的 `data-table` viewBox 为 `[-d, -i, 1, i+r]`（占位宽 1）；居中排布时真实宽度为 `2 * (-d)`。
  let bodyW = tableBox[0] > 0 ? tableBox[0] * 2 : 0;
  if (!(bodyW > 0) || !Number.isFinite(bodyW)) {
    bodyW = outerBox ? outerBox[2] : 0;
  }
  const bodyH = tableBox[3];
  const bodyY = tableBox[1];
  if (!(bodyW > 0) || !(bodyH > 0)) return null;

  const tagW = labelBox[0] > 0 ? labelBox[0] : 0;
  const tagH = labelBox[3];
  const tagY = labelBox[1];

  const defsNode = findFirst(adaptor, outerSvg, el => adaptor.kind(el) === "defs");
  const bodyDefs = defsNode ? adaptor.clone(defsNode) : null;
  const bodySvg = buildStandaloneSvg(adaptor, bodyDefs, unwrapFlipGroupChildren(adaptor, tableSvg));
  const bodyViewBox = [0, bodyY, bodyW, bodyH];
  const eqLinks = stripAnchorsAndCollectLinks(adaptor, bodySvg, bodyViewBox);
  const bodyOut = finalizeSvg(adaptor, bodySvg, bodyViewBox);

  let tagOut = null;
  if (tagW > 0 && tagH > 0) {
    const tagDefs = defsNode ? adaptor.clone(defsNode) : null;
    const tagSvg = buildStandaloneSvg(adaptor, tagDefs, unwrapFlipGroupChildren(adaptor, labelsSvg));
    stripAnchorsAndCollectLinks(adaptor, tagSvg, [0, tagY, tagW, tagH]);
    tagOut = finalizeSvg(adaptor, tagSvg, [0, tagY, tagW, tagH]);
  }
  return { bodyOut, tagOut, eqLinks };
}

function applyKnownLabels(texJax, knownLabels) {
  if (!knownLabels || !texJax.parseOptions || !texJax.parseOptions.tags) return;
  const all = texJax.parseOptions.tags.allLabels;
  if (!all) return;
  for (let i = 0; i < knownLabels.length; i++) {
    const entry = knownLabels[i];
    if (!entry || entry.length < 2) continue;
    const label = String(entry[0]);
    const tag = String(entry[1]);
    if (label) {
      all[label] = { tag, id: "mjx-eqn:" + label };
    }
  }
}

function createTeXDocument(tagsMode, enablePhysics, useXypic) {
  const packages = BASE_PACKAGES.slice();
  if (enablePhysics) packages.push("physics");
  if (useXypic && xypicLoaded) packages.push("xypic");
  const TeX = MathJax.startup.document.inputJax[0].constructor;
  const texJax = new TeX({
    packages,
    macros: ITEX_MACROS,
    tags: tagsMode,
    useLabelIds: true,
    maxBuffer: 10240,
    noundefined: { color: UNDEFINED_SENTINEL }
  });
  const doc = MathJax._.mathjax.mathjax.document("", {
    InputJax: texJax,
    OutputJax: MathJax.startup.document.outputJax
  });
  return { texJax, doc };
}

async function convert(tex, display, options) {
  const opts = options || {};
  const tagsMode =
    opts.tagsMode === "ams" || opts.tagsMode === "all" ? opts.tagsMode : "none";
  const enablePhysics = Boolean(opts.enablePhysics);
  const eqStart = Number.isFinite(opts.equationStart) ? Math.max(0, opts.equationStart | 0) : 0;
  const knownLabels = Array.isArray(opts.knownLabels) ? opts.knownLabels : null;
  const macroPreamble = typeof opts.macroPreamble === "string" ? opts.macroPreamble : "";
  const needsXypic = XYPIC_RE.test(tex) || (macroPreamble ? XYPIC_RE.test(macroPreamble) : false);

  if (needsXypic) {
    await ensureXypic();
  }

  const convOpts = {
    display,
    em: 16,
    ex: 8,
    // 兼顾 flalign/multline 的 100% 宽度排版上限，避免展开为数万像素超出光栅预算。
    containerWidth: 720,
    family: cjkFamily
  };

  // 每次渲染使用独立 TeX 实例，避免 `\newcommand`/`\begingroup`/`\label` 跨公式串扰。
  while (true) {
    try {
      const { texJax, doc } = createTeXDocument(tagsMode, enablePhysics, needsXypic);
      texJax.parseOptions.tags.reset(eqStart);
      applyKnownLabels(texJax, knownLabels);

      if (macroPreamble) {
        try {
          doc.convert(macroPreamble, Object.assign({}, convOpts, { display: true }));
        } catch (err) {
          if (err && err.retry) throw err;
          // 前置宏语法异常时忽略，防止破坏后续所有公式。
        }
        texJax.parseOptions.tags.reset(eqStart);
        applyKnownLabels(texJax, knownLabels);
      }

      return doc.convert(tex, convOpts);
    } catch (error) {
      if (!error || !error.retry) throw error;
      await error.retry;
    }
  }
}

globalThis.__pumiceSetFont = function (family) {
  if (family) cjkFamily = family;
};

globalThis.__pumiceRender = function (id, tex, display, options) {
  convert(tex, display, options)
    .then(node => {
      const adaptor = MathJax.startup.adaptor;
      const err = findError(adaptor, node);
      if (err) throw new Error(err);
      const svg = findFirst(adaptor, node, el => adaptor.kind(el) === "svg");
      if (!svg) throw new Error("MathJax 未生成公式");

      // 带 `\tag` 或自动编号的块公式拆分为主公式与编号两个独立 SVG，避免占位 viewBox=1。
      if (adaptor.hasAttribute(svg, "data-mjx-viewBox")) {
        const split = splitTaggedSvg(adaptor, svg);
        if (split) {
          const payload = {
            svg: split.bodyOut.svg,
            width: split.bodyOut.width,
            ascent: split.bodyOut.ascent,
            descent: split.bodyOut.descent,
            has_text: split.bodyOut.hasText,
            eq_links: split.eqLinks
          };
          if (split.tagOut) {
            payload.tag_svg = split.tagOut.svg;
            payload.tag_width = split.tagOut.width;
            payload.tag_ascent = split.tagOut.ascent;
            payload.tag_descent = split.tagOut.descent;
            payload.tag_has_text = split.tagOut.hasText;
          }
          __pumiceFinish(id, JSON.stringify(payload));
          return;
        }
      }

      const viewBox = parseViewBox(adaptor.getAttribute(svg, "viewBox"));
      if (!viewBox) throw new Error("公式缺少 viewBox");
      const [, , width, height] = viewBox;
      if (width <= 0 || height <= 0) throw new Error("公式为空");

      if (!hasDrawable(adaptor, svg)) {
        if (MACRO_DEF_RE.test(tex)) {
          __pumiceFinish(id, JSON.stringify({ empty_macro: true }));
          return;
        }
      }

      const eqLinks = stripAnchorsAndCollectLinks(adaptor, svg, viewBox);
      const out = finalizeSvg(adaptor, svg, viewBox);
      __pumiceFinish(
        id,
        JSON.stringify({
          svg: out.svg,
          width: out.width,
          ascent: out.ascent,
          descent: out.descent,
          has_text: out.hasText,
          eq_links: eqLinks
        })
      );
    })
    .catch(error => {
      const msg = String(error && error.message ? error.message : error).split("\n")[0];
      __pumiceFinish(id, JSON.stringify({ error: msg }));
    });
};

async function convertToMml(tex, display, options) {
  const opts = options || {};
  const tagsMode =
    opts.tagsMode === "ams" || opts.tagsMode === "all" ? opts.tagsMode : "none";
  const enablePhysics = Boolean(opts.enablePhysics);
  const eqStart = Number.isFinite(opts.equationStart) ? Math.max(0, opts.equationStart | 0) : 0;
  const knownLabels = Array.isArray(opts.knownLabels) ? opts.knownLabels : null;
  const macroPreamble = typeof opts.macroPreamble === "string" ? opts.macroPreamble : "";
  const needsXypic = XYPIC_RE.test(tex) || (macroPreamble ? XYPIC_RE.test(macroPreamble) : false);

  if (needsXypic) {
    await ensureXypic();
  }

  const STATE = MathJax._.core.MathItem.STATE;
  const convOpts = {
    display,
    em: 16,
    ex: 8,
    containerWidth: 720,
    family: cjkFamily,
    end: STATE.CONVERT
  };

  while (true) {
    try {
      const { texJax, doc } = createTeXDocument(tagsMode, enablePhysics, needsXypic);
      texJax.parseOptions.tags.reset(eqStart);
      applyKnownLabels(texJax, knownLabels);

      if (macroPreamble) {
        try {
          doc.convert(macroPreamble, Object.assign({}, convOpts, { display: true }));
        } catch (err) {
          if (err && err.retry) throw err;
        }
        texJax.parseOptions.tags.reset(eqStart);
        applyKnownLabels(texJax, knownLabels);
      }

      const root = doc.convert(tex, convOpts);
      const Visitor = MathJax._.core.MmlTree.SerializedMmlVisitor.SerializedMmlVisitor;
      const visitor = new Visitor();
      return visitor.visitTree(root);
    } catch (error) {
      if (!error || !error.retry) throw error;
      await error.retry;
    }
  }
}

globalThis.__pumiceTexToMml = function (id, tex, display, options) {
  convertToMml(tex, display, options)
    .then(mathml => {
      if (!mathml || typeof mathml !== "string") {
        throw new Error("MathJax 未生成 MathML");
      }
      __pumiceFinish(id, JSON.stringify({ mathml }));
    })
    .catch(error => {
      const msg = String(error && error.message ? error.message : error).split("\n")[0];
      __pumiceFinish(id, JSON.stringify({ error: msg }));
    });
};
