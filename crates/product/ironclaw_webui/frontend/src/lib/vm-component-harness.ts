// Test helper: shared plumbing for rendering one component through the
// `vm.runInNewContext` synthetic-JSX harness (see `src/test/vm-tsx-setup.ts`
// for the `__jsx` factory that produces the `{ strings, values }`-shaped
// tree these helpers walk).
//
// `componentSourceForTest` reads a component's real source, strips its
// `import`/`export` statements (so it can be evaluated standalone inside a
// vm sandbox with its free variables injected as context globals), and
// renames the named export to a plain function the vm script assigns onto
// `globalThis.__testExports`.
//
// `findComponent` / `componentProps` walk the rendered synthetic tree to
// locate a child component reference and read the props passed to it.
//
// Not a test file itself (no `.test.` in the name) so the test runner skips
// it.
import { moduleSourceForVm } from "./vm-inline-source";
import type { VmComponentProps } from "../test-support/dynamic-test-types";

export type { VmComponentProps } from "../test-support/dynamic-test-types";

/**
 * Synthetic component props are assembled from transpiled source at runtime,
 * so their keys and values are intentionally dynamic. Centralizing that seam
 * keeps individual tests free of repeated broad casts.
 */
export function componentSourceForTest(fileUrl: URL, exportName: string): string {
  return `${moduleSourceForVm(fileUrl)}\nglobalThis.__testExports = { ${exportName} };`;
}

export function findComponent(node, component) {
  if (!node || typeof node !== "object") return null;
  if (!Array.isArray(node.values)) return null;
  const componentIndex = node.values.indexOf(component);
  if (componentIndex >= 0) {
    return node;
  }
  for (const value of node.values) {
    const found = findComponent(value, component);
    if (found) return found;
  }
  return null;
}

// HTML attribute names may contain hyphens (for example, data-testid).
export const HTML_ATTRIBUTE_PATTERN = /([A-Za-z][A-Za-z0-9-]*)=\s*$/;

export function componentProps(node, component): VmComponentProps {
  const props: VmComponentProps = {};
  const start = node.values.indexOf(component);
  for (let index = start + 1; index < node.values.length; index += 1) {
    const name = node.strings[index]?.match(HTML_ATTRIBUTE_PATTERN)?.[1];
    if (name) props[name] = node.values[index];
  }
  return props;
}

export function visit(node, fn) {
  if (Array.isArray(node)) {
    for (const item of node) visit(item, fn);
    return;
  }
  if (!node || typeof node !== "object") return;
  fn(node);
  if (Array.isArray(node.values)) {
    for (const value of node.values) visit(value, fn);
  }
}

export function collectScalars(root) {
  const scalars = [];
  visit(root, (node) => {
    if (!Array.isArray(node.values)) return;
    for (const value of node.values) {
      if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") {
        scalars.push(value);
      }
    }
  });
  return scalars;
}

export function collectTemplateText(root) {
  const text = [];
  visit(root, (node) => {
    if (Array.isArray(node.strings)) text.push(...node.strings);
  });
  return text.join("");
}

export function valuesAfter(root, fragment) {
  const values = [];
  visit(root, (node) => {
    if (!Array.isArray(node.strings) || !Array.isArray(node.values)) return;
    node.strings.forEach((part, index) => {
      if (part.includes(fragment)) values.push(node.values[index]);
    });
  });
  return values;
}

export function allComponentProps(root, component) {
  const props = [];
  visit(root, (node) => {
    if (!Array.isArray(node.values)) return;
    for (let index = 0; index < node.values.length; index += 1) {
      if (node.values[index] !== component) continue;
      const current = {};
      for (let propIndex = index + 1; propIndex < node.values.length; propIndex += 1) {
        const name = node.strings[propIndex]?.match(/([A-Za-z][A-Za-z0-9-]*)=\s*$/)?.[1];
        if (name) current[name] = node.values[propIndex];
      }
      props.push(current);
    }
  });
  return props;
}

export function allNativeProps(root, tagName) {
  const props = [];
  visit(root, (node) => {
    if (!Array.isArray(node.strings) || !node.strings.join("").includes(`<${tagName}`)) return;
    const current = {};
    node.strings.forEach((part, index) => {
      const name = part.match(/([A-Za-z][A-Za-z0-9-]*)=\s*$/)?.[1];
      if (name) current[name] = node.values[index];
    });
    props.push(current);
  });
  return props;
}

export function findComponentNode(root, component) {
  let found = null;
  visit(root, (node) => {
    if (!found && Array.isArray(node.values) && node.values.includes(component)) {
      found = node;
    }
  });
  return found;
}

export function findComponentNodes(root, component) {
  const found = [];
  visit(root, (node) => {
    if (Array.isArray(node.values) && node.values.includes(component)) {
      found.push(node);
    }
  });
  return found;
}

export function findHandler(node, bodyMarker, seen = new Set()) {
  if (typeof node === "function") {
    return String(node).includes(bodyMarker) ? node : null;
  }
  if (!node || typeof node !== "object" || seen.has(node)) return null;
  seen.add(node);
  const children = Array.isArray(node) ? node : Object.values(node);
  for (const child of children) {
    const found = findHandler(child, bodyMarker, seen);
    if (found) return found;
  }
  return null;
}

export function findNode(value, predicate, seen = new Set()) {
  if (!value || typeof value !== "object" || seen.has(value)) return null;
  seen.add(value);
  if (Array.isArray(value)) {
    for (const candidate of value) {
      const match = findNode(candidate, predicate, seen);
      if (match) return match;
    }
    return null;
  }
  if (predicate(value)) return value;

  for (const key of ["children", "values"]) {
    const candidates = Array.isArray(value[key]) ? value[key] : [];
    for (const candidate of candidates) {
      const match = findNode(candidate, predicate, seen);
      if (match) return match;
    }
  }
  return null;
}

export function component(name) {
  return function TestComponent() {
    return name;
  };
}
