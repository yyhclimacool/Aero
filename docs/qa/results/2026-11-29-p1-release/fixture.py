"""Generate a P1 or P2 release window fixture."""
import argparse
from pathlib import Path
import os

parser = argparse.ArgumentParser()
parser.add_argument('vault', type=Path)
parser.add_argument('--scenario', choices=('P1', 'P2'), default='P1')
parser.add_argument('--fillers', type=int)
args = parser.parse_args()
args.vault.mkdir(parents=True, exist_ok=True)
scenario = args.scenario
long_note = scenario == 'P2'
fillers = args.fillers if args.fillers is not None else (9878 if long_note else 982)
document_id = "d-01arz3ndektsv4rrffq69g5fav"
block_id = "b-01arz3ndektsv4rrffq69g5fav"
source = f"---\ntitle: {scenario} Source\naero:\n  id: {document_id}\n---\n\nSYNC-{scenario} 预期字形 · S0 ^{block_id}\n"
source_note = args.vault / f'{scenario} Source.md'
source_note.write_text(source, encoding='utf-8')
reference = f"![[id:{document_id}#^{block_id}|{scenario} Source]]"

blocks = [
    f"# {scenario} Release QA",
    "输入延迟 probe · Render 中文 é 👨‍👩‍👧‍👦 · END",
]
blocks.extend([reference] * (20 if long_note else 10))
if long_note:
    for level in range(10, 2, -1):
        blocks.extend([f"{':' * level}highlight", f"第 {11 - level} 层，**嵌套正文**。"])
    blocks.extend(':' * level for level in range(3, 11))
    blocks.extend(["- 长文档列表项", "```text\n长文档代码块\n```"])
else:
    blocks.append(
        ":::::highlight\n\n外层测试。\n\n::::highlight\n\n中层测试。\n\n"
        ":::highlight\n\n内层 **Markdown** 与 Unicode 字素。\n\n:::\n\n::::\n\n:::::"
    )
sentences = [
    "今天继续读设计记录，检查混合文字的自动折行、字形间距与真实窗口中的选区。",
    "The editor preserves an English word at the boundary and shares its shaped text with selection.",
    "正文包含 **加粗段落**、\x60inline code\x60、é、👨‍👩‍👧‍👦 和全角标点（括号）。",
    "The viewport reuses editor presenters as rows enter and leave the visible region.",
    "滚动时观察段落间距与正文色，核对换行前后没有漏画。中英文和链接在一个列表项目中也能共存。",
    "We compare the first changed compositor frame with the event timestamp after warming up the document.",
    "记录本地事务与同步引用的显示时序，先观察窗口，再对照保存与索引耗时。",
    "Mixed scripts and grapheme clusters make the fixture closer to everyday notes.",
    "For each visible row we retain stable offsets through pointer hit testing, horizontal alignment, and mixed-font markup during ordinary edits.",
    "这一节有公式 $E=mc^2$ 和显式换行。<br>第二行含 Unicode。 {align=justify}",
]
for number in range(1, fillers + 1):
    if long_note and number <= 80 * 120 and number % 120 == 0:
        blocks.append(reference)
    start = number % (len(sentences) - 1)
    rotated = sentences[start:-1] + sentences[:start] + sentences[-1:]
    remainder = " ".join(rotated)
    blocks.append(f"段落 {number:04d} · {scenario}-{number:04d}。 {remainder}")
note = args.vault / f'{scenario}.md'
note.write_text("\n\n".join(blocks) + "\n", encoding='utf-8')
os.utime(note, (1780000000, 1780000000))
os.utime(source_note, (1779900000, 1779900000))
print(f"{note}: {note.stat().st_size} bytes, {fillers} filler paragraphs")
