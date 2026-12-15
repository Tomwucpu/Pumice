// 无头 QuickJS 环境下运行模块化 MathJax 4.1.0（liteDOM + TeX + mhchem + SVG）。
// 宿主提前注入：
//   - __pumiceLoad(path): 按路径加载并执行本地内置脚本
//   - __pumiceFinish(id, json): 回传单次排版结果或错误
//   - __pumiceReady(ok, error): 初始化完成或失败通知
globalThis.global = globalThis;

let cjkFamily = "Microsoft YaHei";

globalThis.MathJax = {
  loader: {
    paths: {
      mathjax: "/mathjax",
      "mathjax-newcm": "/newcm",
      fonts: "/fonts"
    },
    load: [
      "adaptors/liteDOM",
      "input/tex",
      "output/svg",
      "[tex]/mhchem"
    ],
    dependencies: {
      "[tex]/mhchem": ["input/tex"],
      "[tex]/ams": ["input/tex"],
      "[tex]/newcommand": ["input/tex"]
    },
    require(file) {
      return Promise.resolve().then(() => __pumiceLoad(file));
    },
    failed(error) {
      __pumiceReady(false, String(error && error.message ? error.message : error));
    }
  },
  tex: {
    packages: {
      "[+]": ["mhchem", "textmacros"],
      "[-]": ["require", "autoload", "noundefined"]
    },
    maxBuffer: 10240,
    tags: "none"
  },
  output: {
    font: "mathjax-newcm",
    mtextInheritFont: true,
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

function findSvg(adaptor, root) {
  let found = null;
  walk(adaptor, root, node => {
    if (adaptor.kind(node) === "svg") {
      found = node;
      return false;
    }
  });
  return found;
}

async function convert(tex, display) {
  const options = {
    display,
    em: 16,
    ex: 8,
    containerWidth: 100000,
    family: cjkFamily
  };
  // 新字形按需加载时 MathJax 会抛出带 retry Promise 的异常，等待对应本地分片后重试。
  while (true) {
    try {
      return MathJax.tex2svg(tex, options);
    } catch (error) {
      if (!error || !error.retry) throw error;
      await error.retry;
    }
  }
}

globalThis.__pumiceSetFont = function (family) {
  if (family) cjkFamily = family;
};

globalThis.__pumiceRender = function (id, tex, display) {
  convert(tex, display)
    .then(node => {
      const adaptor = MathJax.startup.adaptor;
      const err = findError(adaptor, node);
      if (err) throw new Error(err);
      const svg = findSvg(adaptor, node);
      if (!svg) throw new Error("MathJax 未生成公式");
      const viewBox = adaptor.getAttribute(svg, "viewBox");
      if (!viewBox) throw new Error("公式缺少 viewBox");
      const parts = viewBox.trim().split(/[\s,]+/).map(Number);
      if (parts.length !== 4 || parts.some(v => !Number.isFinite(v))) {
        throw new Error("公式 viewBox 无效");
      }
      const [, y, width, height] = parts;
      if (width <= 0 || height <= 0) throw new Error("公式为空");
      adaptor.setAttribute(svg, "xmlns", "http://www.w3.org/2000/svg");
      adaptor.setAttribute(svg, "width", String(width));
      adaptor.setAttribute(svg, "height", String(height));
      adaptor.removeAttribute(svg, "style");
      let hasText = false;
      walk(adaptor, svg, el => {
        if (adaptor.kind(el) === "text") {
          hasText = true;
          adaptor.setAttribute(el, "font-family", cjkFamily);
        }
      });
      __pumiceFinish(
        id,
        JSON.stringify({
          svg: adaptor.outerHTML(svg),
          width,
          ascent: -y,
          descent: y + height,
          has_text: hasText
        })
      );
    })
    .catch(error => {
      const msg = String(error && error.message ? error.message : error).split("\n")[0];
      __pumiceFinish(id, JSON.stringify({ error: msg }));
    });
};
