const zh = document.documentElement.lang === 'zh-CN';
const byId = id => document.getElementById(id);
const ram = byId('ram');
const first = byId('first');
const second = byId('second');

function calculate() {
  const budget = Number(ram.value) * 5 / 8;
  first.max = budget;
  second.max = ram.value;
  const free = budget - Number(first.value);
  const fits = Number(second.value) <= free;
  byId('a').textContent = first.value + ' GiB';
  byId('b').textContent = second.value + ' GiB';
  byId('verdict').textContent = fits
    ? (zh ? '允许启动' : 'Job allowed')
    : (zh ? '预算不足' : 'Job refused');
  byId('verdict').parentElement.classList.toggle('fit', fits);
  byId('remaining').textContent = zh
    ? `可用 ${free} / ${budget} GiB`
    : `${free} of ${budget} GiB available`;
}

for (const input of [ram, first, second]) input.addEventListener('input', calculate);
calculate();

const copy = byId('copy');
copy.addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText(byId('cmd').textContent);
    copy.textContent = zh ? '已复制' : 'Copied';
  } catch {
    const selection = window.getSelection();
    selection.selectAllChildren(byId('cmd'));
    copy.textContent = zh ? '按 ⌘C 复制' : 'Press ⌘C';
  }
  setTimeout(() => { copy.textContent = zh ? '复制' : 'Copy'; }, 2500);
});
