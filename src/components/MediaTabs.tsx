import type { MediaKind } from "../types";
import { formatCompactCount } from "../utils";

interface MediaTabsProps {
  tab: MediaKind;
  onTabChange: (tab: MediaKind) => void;
  videoCount: number;
  imageCount: number;
}

/** 侧栏和收起后的顶栏共用入口，收起目录栏也能切换媒体库。 */
export function MediaTabs({ tab, onTabChange, videoCount, imageCount }: MediaTabsProps) {
  return (
    <div className="media-tabs" role="tablist" aria-label="媒体库切换">
      <button role="tab" type="button" aria-selected={tab === "video"} className={`media-tab${tab === "video" ? " media-tab-active" : ""}`} onClick={() => onTabChange("video")}>
        视频 <span className="media-tab-count">{formatCompactCount(videoCount)}</span>
      </button>
      <button role="tab" type="button" aria-selected={tab === "image"} className={`media-tab${tab === "image" ? " media-tab-active" : ""}`} onClick={() => onTabChange("image")}>
        图片 <span className="media-tab-count">{formatCompactCount(imageCount)}</span>
      </button>
      <button role="tab" type="button" aria-selected={tab === "qq"} className={`media-tab${tab === "qq" ? " media-tab-active" : ""}`} onClick={() => onTabChange("qq")}>
        QQ
      </button>
    </div>
  );
}
