from pathlib import Path
import hashlib
import json
import os
import sys

root = Path(sys.argv[1])
root.mkdir()
notes = {
    '00-首页.md': '---\ntitle: 验收首页\ntags: [qa]\n---\n\n# 验收首页\n\n点击正文标签 #qa，进入侧栏搜索。\n\n导航：[[目标]] · [[Alpha]] · [[Beta]]。\n\n## 起点 Start\n\n起点正文 START-MARK。\n\n' + '\n\n'.join(f'首页段落 {i:02d}，用于检查滚动与导航位置。' for i in range(1, 21)) + '\n\n## 中部 Middle\n\n中部正文 MIDDLE-MARK。\n\n' + '\n\n'.join(f'后半段落 {i:02d}，保持独立的编辑块。' for i in range(1, 21)) + '\n\n## 终点 Final Anchor\n\n终点正文 FINAL-MARK。\n',
    '目标.md': '---\ntitle: 目标笔记\ntags: [qa]\naliases: [TargetAlias]\n---\n\n# 目标笔记\n\n唯一目标正文 TARGET-MARK。\n\n[[00-首页]]\n',
    'Alpha.md': '---\ntitle: Alpha\ntags: [qa]\n---\n\n# Alpha\n\nAlpha 输入区域，中文与 English。\n\n第二段 ALPHA-END。\n\n```text\n#qa 代码保留\n```\n\n| key | value |\n| --- | --- |\n| alpha | table |\n',
    'Beta.md': '# Beta\n\nBeta 输入区域，独立撤销。 #qa/tools\n\n> [!NOTE] Beta callout\n> 独立内容，不能写入 Alpha。\n\n- Beta item\n',
    'Gamma.md': '# Gamma\n\nGamma 输入区域，第三栏。\n\n第三段 GAMMA-END。\n',
    '无标题.md': '这篇笔记没有 Markdown 标题。\n',
}
for i in range(1, 206):
    notes[f'来源-{i:03d}.md'] = f'---\ntitle: 来源 {i:03d}\n---\n\n来源位置 SRC-{i:03d}。 [[目标]]\n\n来源尾部 END-{i:03d}。\n'
for name, body in notes.items():
    path = root / name
    path.write_text(body, encoding='utf-8')
    os.utime(path, (1780000000, 1780000000))
os.utime(root / '00-首页.md', None)
manifest = {name: hashlib.sha256((root / name).read_bytes()).hexdigest() for name in notes}
(root.parent / 'original-hashes.json').write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding='utf-8')
print(f'{len(notes)} notes; 206 references to 目标.md')
