import { icon } from './icons.js';

export const folderKey = directory => directory.replace(/\\+$/, '').toLowerCase();
export const folderName = directory => directory.split('\\').filter(Boolean).at(-1) || directory;

export class FolderTree {
  constructor(element, reportError) {
    this.element = element;
    this.reportError = reportError;
    this.roots = [];
    this.selected = '';
    this.selectedRows = [];
  }

  async refresh() {
    const { locations, drives } = await window.cmdn.roots();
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
    const node = { folder, depth, children, row, select, nodes: [] };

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
      if (!node.nodes.length) {
        node.leaf = true;
        node.select.classList.add('is-leaf');
        node.select.removeAttribute('aria-expanded');
        node.children.hidden = true;
      }
    }).catch(() => {
      node.loading = null;
      this.setExpanded(node, false);
      if (report) this.reportError('フォルダーの内容を読み込めませんでした。', node.folder.path);
    });
    await node.loading;
  }

  markSelected(node) {
    node.row.classList.add('is-current');
    node.select.setAttribute('aria-current', 'true');
    this.selectedRows.push(node);
  }

  async select(directory) {
    const key = folderKey(directory);
    this.selected = key;
    for (const node of this.selectedRows) {
      node.row.classList.remove('is-current');
      node.select.removeAttribute('aria-current');
    }
    this.selectedRows = [];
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
