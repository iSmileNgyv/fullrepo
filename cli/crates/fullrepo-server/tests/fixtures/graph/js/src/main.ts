import { create as make } from '@app/tools';
import type { Shape } from './shape.js';
import * as ui from '@example/ui';
import './boot';
export * from './tools';
const message = "import 'ignored'";
const template = `require('ignored') ${make()}`;
export const render = (item: Shape) => {
  ui.paint();
  obj.paint();
  duplicate();
  import('./boot');
  require('./boot');
  import(item);
  require(item);
  obj[item]();
};
