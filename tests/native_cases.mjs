// What the pages of tests/native_app show, and what they show after each click. [path, what is read, then each step:
// the id to click (or `[id, value]` to type), and what is read then]. tests/native_test.mjs runs them.
const T = (path, read, ...steps) => ({ path, read, steps });

export const cases = [
  T('/v/expr', ['label'], [null, 'zero'], ['inc', 'some'], ['inc', 'many']),
  T('/v/assign', ['label'], [null, 'zero'], ['inc', 'some'], ['inc', 'many']),
  T('/v/declared', ['label'], [null, 'ZERO/1'], ['inc', 'SOME/2'], ['inc', 'MANY/3']),
  T('/v/match', ['label', 'size'], [null, 'zero', 'none'], ['inc', 'some', 'few'], ['inc', 'many 2', 'few'], ['inc', 'many 3', 'lots']),
  T('/v/early', ['label'], [null, 'zero'], ['inc', 'some'], ['inc', 'many'], ['inc', 'zero'], ['inc', 'some']),
  T('/v/both', ['label'], [null, 'off 0'], ['inc', 'on 0'], ['inc', 'off 1'], ['inc', 'on 1']),
  T('/v/tail', ['label'], [null, 'even 0'], ['inc', 'odd 1'], ['inc', 'even 2']),
  T('/v/nothing', ['label'], [null, 'close'], ['inc', null]),
  T('/v/markup', ['label'], [null, 'zero'], ['inc', 'some 1'], ['inc', 'some 2']),
  T('/v/title', ['title', 'label'], [null, 'None', '0'], ['inc', 'One of 3', '1'], ['inc', 'Many', 'many']),
  T('/v/handler', ['label'], [null, ''], ['look', 'zero'], ['inc', 'zero'], ['look', 'some'], ['reset', 'reset'], ['look', 'zero']),
  T('/v/loop', ['label'], [null, '4.75 Ship <it>, Docs, Tests'], ['inc', '3.25 Docs, Tests'], ['inc', '3 Tests'], ['inc', '0 ']),
  T('/v/select', ['label'], [null, 'Ship <it>DocsTests'], ['row2', 'Docs #2'], ['inc', 'Ship <it>DocsTests'], ['row3', 'Tests #3']),
  T('/v/lists', ['label', 'list', 'sum'],
    [null, '3 of 3', '1. Ship <it> !2. Docs 3. Tests !', '2 2'],
    ['inc', '3 of 3', '1. Ship <it> !2. Docs 3. Tests !', '2 2'],
    [['q', 'st'], '1 of 3', '1. Tests !', '2 2'],
    ['pick', '1 of 3', '1. Tests !', '3 2+1'],
    ['pick', '1 of 3', '1. Tests !', '2 2'],
    [['q', ''], '3 of 3', '1. Ship <it> !2. Docs 3. Tests !', '2 2']),
  T('/v/numbers', ['label', 'float', 'cast'],
    [null, '3 1 -7 7 3.5', '0.1 0.2|     7|007|2.50 100000000000000000000', '1 7 10 11'],
    ['inc', '-3 -1 7 7 -3.5', '0.30000000000000004 0.8|    -7|-07|2.50 300000000000000070000', '3 249 30 -3']),
  T('/v/calls', ['label'], [null, ''], ['inc', 'HEARD HEY'], ['rename', 'new 1'], ['sum', '6'], ['odd', 'no: 5 is odd'], ['even', 'half 3'],
    ['hidden', /Internal Server Error|No such file/], ['who', 'nobody'], ['rare', 'rare 1'], ['rare', 'rare 1']),
  T('/v/choice', ['bn', 'sn', 'cart', 'count'], [null, '0', '0', 'Cart: 0', '0 in cart'], ['binc', '10', '0', 'Cart: 0', '0 in cart'],
    ['sinc', '10', '1', 'Cart: 0', '0 in cart'], ['cart', '10', '1', 'Cart: 1', '1 in cart']),
  T('/p/list', ['label', 'pairs', 'found', 'long'], [null, 'P1(1)P2<B2(2)P3<B3(3)', '012', 'none', '3 of 3'], ['p2', 'P1(1)P2<B2(2)P3<B3(3)', '012', 'P2 n0', '3 of 3'],
    ['inc', 'P2<B2(2)', '0P11P22P3', 'P2 n0', '3 of 3']),
  T('/m/tabs', ['label', 'draft', 'tags'], [null, 'Home 1', 'none', 'A'], ['inc', 'Posts 1', 'none', 'A'], ['edit', 'Posts 2', 'new #7 Low', 'T1 A'], ['edit', 'Posts 3', 'new #7 Low', 'T2 T1 A'],
    ['all', 'Posts 1', 'new #7 Low', '4'], ['inc', 'About 1', 'new #7 Low', '4'], ['inc', 'Home 1', 'new #7 Low', '4']),
  T('/m/else', ['label'], [null, 'none of 3'], ['inc', 'Docs .. small'], ['inc', 'Tests . big'], ['inc', 'none of 3'], ['inc', 'Docs .. small']),
  T('/m/nested', ['label', 'step'], [null, '', '1'], ['1-t1', '<ann>Ship <it>t1x1', '1'], ['inc', '<ann>Ship <it>t1x1', '2'], ['2-t2', '<ann>Ship <it>t1x1|<ann>Docst2x2', '2'],
    ['inc', '<ann>Ship <it>t1x1|<ann>Docst2x2', '4 big <ann>']),
  T('/m/visitor/P2', ['label'], [null, 'closed'], ['inc', 'P2 (2)'], ['inc', 'closed']),
  T('/m/visitor/zed', ['label'], [null, 'closed'], ['inc', 'nobody']),
  T('/m/cart/admin', ['label'], [null, 'mug:1 '], ['inc', 'apple:2 mug:1 '], ['inc', 'apple:4 mug:1 '], ['none', 'apple:4 gone']),
  T('/m/cart/bob', ['label'], [null, 'mug:1 '], ['inc', 'apple:2 mug:1 ']),
  T('/m/json', ['label'], [null, 'one1 1 y1 3 true 3 9  false 0 0.00'], ['take', 'one1 1 y1 3 true 3 9 4one1 false 0 0.00'], ['inc', 'one2 2 y2 3 true 7 7 4one1 true 8 0.00'], ['take', 'one2 2 y2 3 true 7 7 7one2 true 8 0.00']),
  T('/c/rows', ['label', 'list'], [null, '2 success ', 'DocsTests'], ['inc', '1 success ', 'Tests'], ['reload', '1 success ', 'Tests']),
  T('/c/save', ['label', 'problem', 'half'], [null, 'idle 0 - ', 'none', '  0 '], ['inc', 'error 422 - failed', 'is missing', '  0 '], ['name', 'error 422 - failed', 'is missing', '  0 x'],
    ['inc', 'success 201 x:3 ', 'none', '  0 x'], ['half3', 'success 201 x:3 ', 'none', ' 3 is odd 422 x'], ['half4', 'success 201 x:3 ', 'none', '2  200 2']),
  T('/c/guest/admin', ['label'], [null, '3 rows']),
  T('/c/guest/bob', ['label'], [null, 'guest 0']),
  T('/console', ['count'], [null, 'You have 1 items, 1 of them new.'], ['more', 'You have 2 items, 2 of them new.'], ['more', 'You have 3 items, 3 of them new.']),
  T('/v/hoist', ['label', 'empty'], [null, 'closed', '3'], ['inc', 'day 3', '3'], ['inc', 'closed', '3']),
];

/** The pages of leaks.lynrs: what `#sec` shows an admin after one click; a guest's page never has the secret. */
export const SECRET = 'S3CRET';
export const leaks = ['mixed', 'mixed_back', 'either', 'nested', 'matched', 'cond', 'assign', 'early', 'early_mixed', 'flag', 'flag2', 'not',
  'assigned', 'flagelse', 'flagreset', 'flagsteps', 'flagand', 'hide', 'flagearly', 'tern', 'eqtrue', 'truene', 'mode', 'count', 'option',
  'optlet', 'optnone', 'unread', 'text', 'field', 'iflet', 'handler', 'title', 'state', 'permission'];

/** The pages of casts.lynrs, with how many values each has: after a click they show what the server sends for the next one. */
export const same = { whole: 16, float: 14, char: 5, more: 5 };
