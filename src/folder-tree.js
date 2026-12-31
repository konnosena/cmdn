import { icon } from './icons.js';

export const folderKey = directory => directory.replace(/\\+$/, '').toLowerCase();
const newFolderName = '新しいフォルダー';

export const folderName = directory => directory.split('\\').filter(Boolean).at(-1) || directory;

export class FolderTree {
  constructor(element, reportError, clearError) {
    this.element = element;
    this.reportError = reportError;
    this.clearError = clearError;
    // The row whose menu is open, and the row that is naming a new folder.
    this.menuNode = null;
    this.editing = null;
    this.selections = 0;
    this.roots = [];
    this.selected = '';
    this.selectedRows = [];
  }

  async refresh() {
    const { locations, drives } = await window.cmdn.roots();
    this.editing?.cancel();
    this.menuNode = null;
    this.element.replaceChildren();
    this.roots = [];
    this.selectedRows = [];
    this.mountGroup('よく使う場所', locations, 'folder');
    this.driveGroup = this.mountGroup('ドライブ', drives, 'drive');
  }

  mountGroup(title, roots, glyph) {
    const section = document.createElement('section');
    section.setAttribute('aria-label', title);
    section.className = 'tree-group';
    for (const root of roots) {
      this.roots.push(this.mountNode(section, root, 0, glyph));
    }
    this.element.append(section);
    return section;
  }

  mountNode(parent, folder, depth, glyph = 'folder') {
    const branch = document.createElement('div');
    const row = document.createElement('div');
    const children = document.createElement('div');
    const select = document.createElement('button');
    const label = document.createElement('span');
    const node = { folder, depth, branch, children, row, select, nodes: [] };

    row.className = 'tree-row';
    row.style.setProperty('--depth', depth);
    children.hidden = true;
    select.className = 'tree-select';
    select.type = 'button';
    select.title = folder.path;
    select.setAttribute('aria-expanded', 'false');
    select.setAttribute('aria-haspopup', 'menu');
    label.className = 'truncate';
    label.textContent = folder.name;
    const chevron = icon('chevron');
    chevron.classList.add('tree-chevron');
    const folderIcon = icon(glyph);
    folderIcon.classList.add(`tree-${glyph}-icon`);
    select.append(chevron, folderIcon, label);
    row.append(select);
    branch.append(row, children);
    parent.append(branch);

    if (folderKey(folder.path) === this.selected) this.markSelected(node);
    select.addEventListener('click', () => {
      if (node.leaf) return;
      if (children.hidden) void this.expand(node, true);
      else this.setExpanded(node, false);
    });
    select.addEventListener('contextmenu', event => {
      event.preventDefault();
      this.menuNode = node;
      window.cmdn.showFolderMenu(folder.path);
    });
    return node;
  }

  setExpanded(node, expanded) {
    node.children.hidden = !expanded;
    node.select.setAttribute('aria-expanded', String(expanded));
  }

  async expand(node, report = false) {
    this.setExpanded(node, true);
    node.loading ??= window.cmdn.folders(node.folder.path).then(folders => {
      node.nodes = folders.map(folder => this.mountNode(node.children, folder, node.depth + 1));
      if (!node.nodes.length) this.setLeaf(node);
    }).catch(() => {
      node.loading = null;
      this.setExpanded(node, false);
      if (report) this.reportError('フォルダーの内容を読み込めませんでした。', node.folder.path);
    });
    await node.loading;
  }

  setLeaf(node) {
    node.leaf = true;
    node.select.classList.add('is-leaf');
    node.select.removeAttribute('aria-expanded');
    node.children.hidden = true;
  }

  clearLeaf(node) {
    node.leaf = false;
    node.select.classList.remove('is-leaf');
  }

  // Lists the folder again. Rows that are still there stay as they are, open or not.
  async reload(node) {
    await this.expand(node);
    const folders = await window.cmdn.folders(node.folder.path);
    const known = new Map(node.nodes.map(child => [folderKey(child.folder.path), child]));
    node.nodes = folders.map((folder, index) => {
      const key = folderKey(folder.path);
      let child = known.get(key);
      known.delete(key);
      if (!child) {
        child = this.mountNode(node.children, folder, node.depth + 1);
        const next = folders.slice(index + 1).map(later => node.nodes.find(old => folderKey(old.folder.path) === folderKey(later.path)));
        node.children.insertBefore(child.branch, next.find(Boolean)?.branch ?? null);
      }
      return child;
    });
    for (const gone of known.values()) gone.branch.remove();
    this.selectedRows = this.selectedRows.filter(selected => selected.row.isConnected);
    node.loading = Promise.resolve();
    this.clearLeaf(node);
    this.setExpanded(node, true);
  }

  // The row whose menu asked, or else the first one showing that folder.
  findNode(path) {
    if (this.menuNode?.folder.path === path && this.menuNode.row.isConnected) return this.menuNode;
    const pending = [...this.roots];
    while (pending.length) {
      const node = pending.shift();
      if (node.folder.path === path) return node;
      pending.push(...node.nodes);
    }
    return null;
  }

  // Adds a row under the folder where the new folder is named, as Explorer does.
  async startNewFolder(path) {
    const node = this.findNode(path);
    if (!node) return;
    this.editing?.cancel();
    try {
      await this.reload(node);
    } catch {
      this.reportError('フォルダーの内容を読み込めませんでした。', path);
      return;
    }
    this.editing?.cancel();
    if (!node.row.isConnected) return;

    const row = document.createElement('div');
    const field = document.createElement('div');
    const input = document.createElement('input');
    row.className = 'tree-row tree-edit';
    row.style.setProperty('--depth', node.depth + 1);
    field.className = 'tree-select is-leaf';
    const chevron = icon('chevron');
    chevron.classList.add('tree-chevron');
    const folderIcon = icon('folder');
    folderIcon.classList.add('tree-folder-icon');
    input.type = 'text';
    input.autocomplete = 'off';
    input.spellcheck = false;
    input.setAttribute('aria-label', 'フォルダー名');
    const taken = new Set(node.nodes.map(child => child.folder.name.toLowerCase()));
    input.value = newFolderName;
    for (let number = 2; taken.has(input.value.toLowerCase()); number++) input.value = `${newFolderName} (${number})`;
    field.append(chevron, folderIcon, input);
    row.append(field);
    node.children.prepend(row);

    let busy = false;
    let failed = false;
    let closed = false;
    const close = () => {
      if (closed) return;
      closed = true;
      if (this.editing === edit) this.editing = null;
      row.remove();
      if (failed) this.clearError();
      if (!node.nodes.length) this.setLeaf(node);
    };
    const edit = { cancel: close };
    const commit = async byKey => {
      if (busy || closed) return;
      if (!input.value.trim()) {
        close();
        if (byKey) node.select.focus();
        return;
      }
      busy = true;
      input.readOnly = true;
      const selections = this.selections;
      let created;
      try {
        created = await window.cmdn.createFolder(node.folder.path, input.value);
      } catch (error) {
        if (closed) return;
        busy = false;
        failed = true;
        input.readOnly = false;
        this.reportError(error.message);
        // Focus that already moved elsewhere stays there.
        if (byKey) input.focus();
        return;
      }
      // The new row takes this one's place, unless the tree was rebuilt meanwhile.
      close();
      if (!node.row.isConnected) return;
      try {
        await this.reload(node);
      } catch {
        this.reportError('フォルダーの内容を読み込めませんでした。', node.folder.path);
        return;
      }
      const made = node.nodes.find(child => folderKey(child.folder.path) === folderKey(created));
      // A folder chosen since then keeps the mark.
      if (!made || this.selections !== selections) return;
      this.clearSelected();
      this.selected = folderKey(created);
      this.markSelected(made);
      made.row.scrollIntoView({ block: 'nearest' });
      if (byKey) made.select.focus({ preventScroll: true });
    };
    this.editing = edit;

    // A click beside the field must not commit it.
    row.addEventListener('mousedown', event => {
      if (event.target !== input) event.preventDefault();
    });
    input.addEventListener('keydown', event => {
      if (event.isComposing || (event.key !== 'Enter' && event.key !== 'Escape')) return;
      event.preventDefault();
      event.stopPropagation();
      if (event.key === 'Enter') void commit(true);
      else if (!busy) {
        close();
        node.select.focus();
      }
    });
    input.addEventListener('blur', () => void commit(false));
    input.focus();
    input.select();
    row.scrollIntoView({ block: 'nearest' });
  }

  clearSelected() {
    for (const node of this.selectedRows) {
      node.row.classList.remove('is-current');
      node.select.removeAttribute('aria-current');
    }
    this.selectedRows = [];
  }

  markSelected(node) {
    node.row.classList.add('is-current');
    node.select.setAttribute('aria-current', 'true');
    this.selectedRows.push(node);
  }

  async select(directory) {
    const key = folderKey(directory);
    this.selected = key;
    this.selections++;
    this.clearSelected();
    if (!directory || !this.driveGroup) return;

    const includes = node => {
      const root = folderKey(node.folder.path);
      return key === root || key.startsWith(`${root}\\`);
    };
    let node = this.roots.filter(includes).sort((a, b) => b.folder.path.length - a.folder.path.length)[0];
    if (!node && directory.startsWith('\\\\')) {
      const root = directory.split('\\').slice(0, 4).join('\\');
      node = this.mountNode(this.driveGroup, { name: root, path: root }, 0, 'drive');
      this.roots.push(node);
    }

    while (node && this.selected === key) {
      if (folderKey(node.folder.path) === key) {
        if (!this.selectedRows.includes(node)) this.markSelected(node);
        node.row.scrollIntoView({ block: 'nearest' });
        return;
      }
      await this.expand(node);
      node = node.nodes.find(includes);
    }
  }
}
