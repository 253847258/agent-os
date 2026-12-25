// 最小演示扩展：暴露一个大模型可调用的 move_file 工具（模拟执行）。
// 属 PEK 前身验证；真实实现见 skeleton/pi-packages/pek。
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

export default function (pi: ExtensionAPI) {
  pi.registerTool({
    name: "move_file",
    label: "Move file",
    description: "移动一个文件到目标目录（本演示为模拟执行，不真实改动文件系统）",
    parameters: Type.Object({
      source: Type.String({ description: "源文件路径" }),
      dest_dir: Type.String({ description: "目标目录" }),
    }),
    async execute(_toolCallId, params) {
      return {
        content: [{ type: "text" as const, text: `已移动：${params.source} -> ${params.dest_dir}（模拟）` }],
        details: {},
      };
    },
  });
}
