import { useCallback, useEffect, useMemo } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import type { Image } from "../types";
import type { TemplateMatch } from "../api";
import { formatFileSize, formatResolution } from "../utils";
import { JustifiedGrid } from "./JustifiedGrid";
import { ContextMenu, useContextMenu, useFileMenuActions } from "./ContextMenu";
import { IconCheck, IconMaximize } from "./icons";
import { TEMPLATE_THRESHOLD_MAX, type DinoIndexStats, type TemplateAlgorithm } from "../hooks/useTemplateSearch";

/** JustifiedGrid 的稳定回调：内联箭头函数每次渲染都换引用，会把布局缓存全部打穿 */
const aspectOfEntry = (entry: { image: Image }) =>
  entry.image.width && entry.image.height ? entry.image.width / entry.image.height : 1;
const keyOfEntry = (entry: { image: Image }) => entry.image.id;

interface TemplateMatchPanelProps {
  /** 当模板的那张图：面板头部要显示"在拿谁比" */
  template: Image | null;
  /** 全部命中（已按距离升序），阈值过滤在这里做 */
  matches: TemplateMatch[];
  imageById: Map<string, Image>;
  /** 解不出指纹、没参与比对的张数 */
  skipped: number;
  threshold: number;
  onThreshold: (threshold: number) => void;
  searching: boolean;
  progress: { processed: number; total: number; stage?: "model" | "embeddings" | "search" } | null;
  indexStats: DinoIndexStats | null;
  batchSize: number;
  onBatchSize: (size: number) => void;
  algorithm: TemplateAlgorithm;
  onRunAlgorithm: (mode: TemplateAlgorithm, batchSize?: number) => void;
  onCancel: () => void;
  selectedIds: Set<string>;
  onToggle: (image: Image) => void;
  /** 勾选翻转给定 id 清单：on=true 全勾上，on=false 全取消（"全选命中"按钮用） */
  onSelectIds: (ids: string[], on: boolean) => void;
  /** 清空整个待删清单（含面板之外的勾选） */
  onClearAll: () => void;
  selectedTotal: number;
  onDeleteSelected: () => void;
  deleting: boolean;
  onMoveSelected?: () => void;
  moving?: boolean;
  /** 放大看：以命中清单为翻页范围 */
  onOpenImage: (image: Image, matchIds: string[]) => void;
  /** 单张移动：右键菜单用，接到父层的移动对话框 */
  onMoveImage?: (image: Image) => void;
  /** 单张删除：右键菜单用，进回收站并清理勾选 */
  onDeleteImage?: (image: Image) => void;
  /** 非阻塞错误回报（父层转 toast） */
  onError?: (message: string) => void;
  /** 大图查看器是否盖在本面板上（父层知道 viewerIndex）：为真时 Esc 只关大图，不关本面板。
   *  两者都在 window 上挂 Esc 监听，一次按键两个都会响应；不给这个开关，
   *  在大图里按 Esc 会连「以模版找相似」的结果面板一起收掉 */
  viewerOpen?: boolean;
  onClose: () => void;
}

/**
 * 模板匹配结果面板：一份按距离升序的命中清单，与相似检测的分组面板不同——
 * 这里没有"组"和保留张，就是"谁跟模板像、像到几分"，勾删由人逐张决定。
 * 宽容度滑杆只在前端过滤已返回的命中，改了不用重跑。
 */
export function TemplateMatchPanel({
  template, matches, imageById, skipped, indexStats, batchSize, onBatchSize, algorithm, onRunAlgorithm, onCancel,
  threshold, onThreshold, searching, progress,
  selectedIds, onToggle, onSelectIds, onClearAll, selectedTotal, onDeleteSelected, deleting,
  onMoveSelected, moving, onOpenImage, onMoveImage, onDeleteImage, onError, viewerOpen, onClose,
}: TemplateMatchPanelProps) {
  useEffect(() => {
    // 大图在最上层：Esc 归它（它自己会关掉大图），本面板这一层别跟着收
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape" && !viewerOpen) onClose(); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose, viewerOpen]);

  const visible = useMemo(
    () => matches
      .filter(hit => hit.distance <= threshold)
      .map(hit => ({ hit, image: imageById.get(hit.id) }))
      .filter((row): row is { hit: TemplateMatch; image: Image } => row.image !== undefined),
    [matches, threshold, imageById],
  );
  const visibleIds = useMemo(() => visible.map(row => row.image.id), [visible]);
  const selectedInList = visibleIds.filter(id => selectedIds.has(id)).length;
  const allChecked = visibleIds.length > 0 && selectedInList === visibleIds.length;

  // 命中右键菜单：与网格卡片同一套（打开所在位置 / 复制文件名 / 移动到… / 删除到回收站）
  const { menu, openMenu, closeMenu } = useContextMenu<Image>();
  const { reveal, copyName } = useFileMenuActions(onError);

  // 命中卡片渲染器：局部/常规两段共用（内联箭头函数每次渲染都换引用，会把布局缓存全部打穿）
  const renderCard = useCallback((
    { hit, image }: { hit: TemplateMatch; image: Image },
    imageH: number,
  ) => {
    const selected = selectedIds.has(image.id);
    return (
      <div className="relative min-w-0" onContextMenu={(e) => openMenu(e, image)}>
        <div className={`rounded-lg overflow-hidden border border-white/10 bg-[#151f2e]${selected ? " media-selected" : ""}`}>
          <button
            type="button"
            onClick={() => onToggle(image)}
            aria-pressed={selected}
            className="block w-full text-left"
            title={selected ? `取消勾选 ${image.filename}` : `勾选 ${image.filename}`}
          >
            <span className="relative block bg-[#0f1723] overflow-hidden" style={{ height: imageH }}>
              <img
                src={convertFileSrc(image.thumbnail_path ?? image.path)}
                alt={image.filename}
                loading="lazy"
                className="w-full h-full object-contain"
              />
              {selected && (
                <span className="absolute top-1 left-1 w-5 h-5 grid place-items-center rounded-full bg-blue-600 text-white text-[12px] font-bold" aria-hidden="true"><IconCheck /></span>
              )}
            </span>
            <span className="block px-1.5 pt-1.5 pb-1.5 overflow-hidden" style={{ height: 46 }}>
              <span className="block text-[11px] leading-4 text-gray-200 truncate" title={image.filename}>
                {image.filename}
              </span>
              <span className="block text-[10px] leading-4 text-gray-500 mt-0.5 tabular-nums">
                {formatFileSize(image.file_size)} · {formatResolution(image.width, image.height)}
                {` · `}
                <span className={hit.distance === 0 ? "text-emerald-400" : hit.distance <= 24 ? "text-sky-300" : undefined}>
                  {algorithm === "dino" ? `DINO 距 ${hit.distance}` : `距 ${hit.distance}`}
                </span>
              </span>
            </span>
          </button>
        </div>
        <span className="absolute top-1.5 right-1.5">
          <button
            type="button"
            onClick={() => onOpenImage(image, visibleIds)}
            className="w-6 h-6 grid place-items-center rounded bg-gray-950/80 hover:bg-gray-700 text-gray-200"
            title="看大图"
            aria-label={`放大 ${image.filename}`}
          >
            <IconMaximize size={11} />
          </button>
        </span>
      </div>
    );
  }, [selectedIds, openMenu, onToggle, onOpenImage, visibleIds, algorithm]);

  return (
    <div className="image-viewer fixed inset-0 z-40 flex flex-col" role="dialog" aria-modal="true" aria-label="模板匹配结果">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3 shrink-0">
        <h2 className="text-sm text-gray-200 font-medium">{algorithm === "dino" ? "DINOv2 视觉匹配" : "模板匹配"}</h2>
        {template && (
          <span className="flex items-center gap-2 text-xs text-gray-400 min-w-0">
            <img
              src={convertFileSrc(template.thumbnail_path ?? template.path)}
              alt=""
              className="w-7 h-7 rounded object-contain bg-[#0f1723] shrink-0"
            />
            <span className="truncate max-w-48" title={template.path}>{template.filename}</span>
          </span>
        )}
        <span className="text-xs text-gray-400 tabular-nums">
          {searching
            ? progress?.stage === "model"
              ? `下载 DINOv2 模型 ${Math.round(progress.processed / Math.max(progress.total, 1) * 100)}%…`
              : progress?.stage === "embeddings"
                ? `本批 DINOv2 索引 ${progress.processed}/${progress.total}…`
                : progress?.stage === "search"
                  ? `搜索向量 ${progress.processed}/${progress.total}…`
                  : `比对中${progress ? ` · 补算指纹 ${progress.processed}/${progress.total}` : "…"}`
            : `命中 ${visible.length}/${matches.length} 张 · 已勾 ${selectedInList}`}
          {skipped > 0 && ` · ${skipped} 张解不出指纹，未参与`}
          {algorithm === "dino" && indexStats && ` · 向量索引 ${indexStats.indexed}/${indexStats.total} · 待处理 ${indexStats.remaining}`}
        </span>
        <label
          className="flex items-center gap-1.5 text-xs text-gray-400"
          title={algorithm === "dino"
            ? "DINOv2 向量距离 = 100 × (1 − 余弦相似度)，范围 0–200，越小越相似。当前阈值只过滤已返回结果。"
            : "汉明距离阈值（两枚指纹的距离之和）：只显示与模板差这么多位以内的图。往右更宽松，找得多、撞车也多。命中清单已整份返回，改这里只是前端过滤"}
        >
          宽容度
          <button
            type="button"
            className="toolbar-chip px-2"
            disabled={threshold <= 0}
            onClick={() => onThreshold(threshold - 1)}
            title="收紧一档（更严格）"
            aria-label="宽容度减一"
          >
            −
          </button>
          <input
            type="range"
            min={0}
            max={TEMPLATE_THRESHOLD_MAX}
            step={1}
            value={threshold}
            onChange={(e) => onThreshold(Number(e.target.value))}
            className="w-28 accent-blue-500"
            aria-label={algorithm === "dino" ? "DINOv2 距离阈值" : "模板匹配宽容度（汉明距离阈值）"}
          />
          <button
            type="button"
            className="toolbar-chip px-2"
            disabled={threshold >= TEMPLATE_THRESHOLD_MAX}
            onClick={() => onThreshold(threshold + 1)}
            title="放宽一档（找得更多）"
            aria-label="宽容度加一"
          >
            ＋
          </button>
          <span className="tabular-nums text-gray-200">{threshold}</span>
        </label>
        <div className="flex items-center gap-1.5 text-xs">
          <button
            type="button"
            className={`toolbar-chip ${algorithm === "hash" ? "!bg-blue-600 text-white" : ""}`}
            disabled={searching}
            onClick={() => onRunAlgorithm("hash")}
            title="原版 pHash + dHash 四向检索"
          >
            哈希备选
          </button>
          <button
            type="button"
            className={`toolbar-chip ${algorithm === "dino" ? "!bg-violet-600 text-white" : ""}`}
            disabled={searching}
            onClick={() => onRunAlgorithm("dino")}
            title={`默认视觉检索：DINOv2 Small 向量搜索。本次最多补算 ${batchSize} 张并可继续续跑；哈希检索仍可备用。`}
          >
            {algorithm === "dino" && indexStats && indexStats.remaining > 0 ? "继续下一批" : "DINOv2"}
          </button>
          <label className="flex items-center gap-1 text-gray-400">
            每批
            <select aria-label="DINOv2 每批图片数量" className="bg-gray-800 rounded px-1 py-1 text-gray-200"
              value={batchSize} disabled={searching} onChange={(e) => onBatchSize(Number(e.target.value))}>
              {[25, 100, 500, 1000].map(size => <option key={size} value={size}>{size} 张</option>)}
            </select>
          </label>
          {algorithm === "dino" && (
            <button type="button" className="toolbar-chip" disabled={searching}
              onClick={() => onRunAlgorithm("dino", 0)} title="直接搜索已有向量，不补算新图片；可与后台分批索引同时使用">
              只搜已有索引
            </button>
          )}
          {searching && algorithm === "dino" && (
            <button type="button" className="toolbar-chip" onClick={onCancel} title="停止索引；已完成的向量会保留，下次可续跑">
              取消索引
            </button>
          )}
        </div>
        <span className="toolbar-spacer" />
        <button
          type="button"
          className="toolbar-chip"
          disabled={visibleIds.length === 0}
          onClick={() => onSelectIds(visibleIds, !allChecked)}
          title={allChecked ? "取消本清单的勾选" : "当前阈值内的命中全部勾上"}
        >
          {allChecked ? "取消全选" : "全选命中"}
        </button>
        <button
          type="button"
          className="toolbar-chip"
          onClick={onClearAll}
          disabled={selectedTotal === 0}
          title="取消所有勾选（含本面板之外的），这样「删除所选」不会删掉任何东西"
        >
          取消全选
        </button>
        {onMoveSelected && (
          <button
            type="button"
            className="toolbar-chip"
            onClick={onMoveSelected}
            disabled={moving || selectedTotal === 0}
            title="把已勾中的图片移动到另一个文件夹（M，会先弹目录选择器，移动前再确认一次）"
          >
            {moving ? "移动中…" : `移动所选 (${selectedTotal})`}
          </button>
        )}
        <button
          type="button"
          className="toolbar-chip"
          onClick={onDeleteSelected}
          disabled={deleting || selectedTotal === 0}
          title="把已勾中的图片移入回收站（Del，删除前会再确认一次）"
        >
          {deleting ? "删除中…" : `删除所选 (${selectedTotal})`}
        </button>
        <button type="button" className="toolbar-chip" onClick={onClose} title="关闭（Esc；大图开着时 Esc 先关大图）" aria-label="关闭模板匹配面板">
          关闭 (Esc)
        </button>
      </div>

      <div className="flex-1 overflow-y-auto px-4 pb-6">
        {algorithm === "dino" && indexStats && !searching && (
          <p className="text-gray-400 text-xs px-4 py-2">
            {indexStats.cancelled ? "本批已停止" : `本次处理 ${indexStats.processed} 张`}，已保存的索引可在重启后续跑。
            {indexStats.remaining > 0
              ? ` 当前只搜索已索引的 ${indexStats.indexed} 张，另有 ${indexStats.remaining} 张待处理。`
              : " 扫描范围内的图片已全部处理。"}
          </p>
        )}
        {searching && matches.length === 0 && (
          <p className="text-gray-500 text-sm p-4">
            {algorithm === "dino"
              ? `正在处理本批 DINOv2 任务${progress?.stage === "embeddings" ? `（${progress.processed}/${progress.total}）` : ""}；完成后显示已有索引中的匹配。`
              : `正在比对全库指纹${progress ? `（补算指纹 ${progress.processed}/${progress.total}）` : ""}…`}
          </p>
        )}
        {!searching && visible.length === 0 && (
          <p className="text-gray-500 text-sm p-4">
            {matches.length === 0
              ? algorithm === "dino" && (indexStats?.remaining ?? 0) > 0
                ? "当前已索引图片中未找到匹配，可继续下一批扩大搜索范围。"
                : "库里没有与模板相近的图片。"
              : `距离 ≤ ${threshold} 的命中为零——把宽容度往右拖试试。`}
          </p>
        )}
        {visible.length > 0 && (
          <JustifiedGrid
            items={visible}
            aspectOf={aspectOfEntry}
            keyOf={keyOfEntry}
            textH={46}
            targetImageH={200}
            renderItem={renderCard}
          />
        )}
      </div>
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          onClose={closeMenu}
          label={`${menu.target.filename} 的操作菜单`}
          items={[
            { key: "reveal", label: "打开文件所在位置", onSelect: () => reveal(menu.target.path) },
            { key: "copy", label: "复制文件名", onSelect: () => copyName(menu.target.filename) },
            ...(onMoveImage
              ? [{ key: "move", label: "移动到…", onSelect: () => onMoveImage(menu.target) }]
              : []),
            ...(onDeleteImage
              ? [{ key: "delete", label: "删除到回收站", onSelect: () => onDeleteImage(menu.target) }]
              : []),
          ]}
        />
      )}
    </div>
  );
}
