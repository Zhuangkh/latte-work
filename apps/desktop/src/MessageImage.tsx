import type { ExtraProps } from "react-markdown";
import { ImagePreview, useImagePreview } from "./ImageGallery";
import { useContext, useEffect, useMemo, useRef, useState } from "react";
import { Image as ImageIcon, ImageOff, LoaderCircle } from "lucide-react";
import { message } from "./api";
import { imageRead } from "./AttachmentImage";
import { classifyLinkHref } from "./inlineReferences";
import { MessageActionsContext, MessageTurnContext } from "./messageActions";
import type { SourceData } from "./sourceLoader";

// Same allowlist as attachment thumbnails: server MIME sniffing never offers
// SVG as image/*, so markup-based images cannot reach the img element.
const IMAGE_MIME = /^(image\/(png|jpeg|gif|webp|bmp|tiff|avif|heic|heif))$/;
/** Shared payload gate for message images and the external-image loader. */
export function isPreviewableImage(data: SourceData): boolean {
  return IMAGE_MIME.test(data.mime) && !data.truncated;
}

type LoadState = {
  url?: string;
  bytes?: Uint8Array;
  mime?: string;
  error?: string;
  loading?: boolean;
};

/** A path that can never render as an image; explain instead of offering a grant. */
function UnavailableImage({ path, hint }: { path: string; hint: string }) {
  return (
    <span className="message-image-placeholder" title={path}>
      <ImageOff size={16} aria-hidden="true" />
      <span>{path}</span>
      <span className="message-image-hint">{hint}</span>
    </span>
  );
}

/** A local file image that renders automatically through its scoped reader. */
function MessageLocalImage({
  path,
  alt,
  granted,
  imageKey,
}: {
  path: string;
  alt: string;
  granted: boolean;
  imageKey: string;
}) {
  const actions = useContext(MessageActionsContext);
  const turnKey = useContext(MessageTurnContext);
  // Project paths read through the existing bounded project reader; absolute
  // paths outside the project go through the display-only message-image
  // reader, which never touches the per-project reference grants.
  const loader = granted ? actions.readProjectFile : actions.loadExternalImage;
  // The provider rebuilds its callback identity on every conversation render;
  // reads key off the path, so the newest callback rides along in a ref
  // instead of retriggering the load effect. The boolean form also re-arms
  // the effect if a reader appears later, so loading cannot stall forever.
  const loaderRef = useRef(loader);
  const projectLoaderRef = useRef(actions.readProjectFile);
  const externalLoaderRef = useRef(actions.loadExternalImage);
  const resolveRef = useRef(actions.resolveReference);
  useEffect(() => {
    loaderRef.current = loader;
    projectLoaderRef.current = actions.readProjectFile;
    externalLoaderRef.current = actions.loadExternalImage;
    resolveRef.current = actions.resolveReference;
  });
  const hasLoader = loader !== undefined;
  const projectScope = granted ? (actions.projectRoot ?? null) : null;
  const [revision, retry] = useState(0);
  const [state, setState] = useState<LoadState>({});
  const resource = useRef<{ url: string } | undefined>(undefined);
  const target = useRef<HTMLElement>(null);
  const preview = useImagePreview(path, true, target, imageKey);
  const name = alt || path.split("/").at(-1) || "图片";
  // Images load lazily once they approach the viewport: the async read and
  // its in-place loading state never delay the rest of the message flow, and
  // off-screen images in a long reply cost no reads at all. The state
  // latches: a loaded image replaces the observed placeholder node, and a
  // detached node only produces non-intersecting notifications, so any later
  // error/retry round must not lose its activation.
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    if (!hasLoader || !target.current) return;
    if (typeof IntersectionObserver === "undefined") {
      setVisible(true);
      return;
    }
    let disposed = false;
    const observer = new IntersectionObserver(
      (entries) => {
        if (disposed) return;
        if (entries.some((entry) => entry.isIntersecting)) {
          setVisible(true);
          observer.disconnect();
        }
      },
      { rootMargin: "120px" },
    );
    observer.observe(target.current);
    return () => {
      disposed = true;
      observer.disconnect();
    };
  }, [hasLoader]);
  function release() {
    if (resource.current) URL.revokeObjectURL(resource.current.url);
    resource.current = undefined;
  }
  useEffect(() => release, []);
  // A selected owner can remount during history regrouping. Resume its read
  // even if the replacement placeholder is outside the viewport.
  const enabled = hasLoader && (visible || preview.open);
  useEffect(() => {
    if (!enabled || !loaderRef.current) return;
    let disposed = false;
    // Cancels chunks beyond the one in flight once the component unmounts or
    // the containing session view goes away.
    const valid = () => !disposed;
    release();
    setState({ loading: true });
    void imageRead(async () => {
      if (granted && resolveRef.current) {
        const resolved = await resolveRef.current(
          { kind: "projectPath", path },
          turnKey,
        );
        if (resolved.kind === "externalPath") {
          if (!externalLoaderRef.current)
            throw new Error("当前视图无法加载图片");
          return externalLoaderRef.current(resolved.path, valid);
        }
        return projectLoaderRef.current!(resolved.path, valid);
      }
      return loaderRef.current!(path, valid);
    }, valid)
      .then((data: SourceData) => {
        if (disposed) return;
        if (!isPreviewableImage(data))
          throw new Error("此文件不能作为图片预览");
        const url = URL.createObjectURL(
          new Blob([data.bytes as BlobPart], { type: data.mime }),
        );
        resource.current = { url };
        // Selection can load an off-screen owner before any intersection.
        // Latch activation before replacing its observed placeholder, so
        // decode retries remain enabled after the dialog closes.
        setVisible(true);
        setState({ url, bytes: data.bytes, mime: data.mime });
      })
      .catch((error) => {
        if (!disposed) {
          release();
          setState({ error: message(error) });
        }
      });
    return () => {
      disposed = true;
    };
  }, [path, granted, projectScope, enabled, revision]);
  const onError = () => {
    release();
    setState({ error: "图片格式无法解码" });
  };
  const payload = useMemo(
    () =>
      state.url && state.bytes && state.mime
        ? { bytes: state.bytes, mime: state.mime }
        : undefined,
    [state.url, state.bytes, state.mime],
  );
  const error = state.error;
  const loading = !error && state.loading;
  const placeholder = (
    <span
      className="message-image-placeholder"
      role={error ? "alert" : loading ? "status" : undefined}
      title={path}
    >
      {error ? (
        <ImageOff size={16} aria-hidden="true" />
      ) : loading ? (
        <LoaderCircle size={16} className="spin" aria-hidden="true" />
      ) : (
        <ImageIcon size={16} aria-hidden="true" />
      )}
      <span>{path}</span>
      {error ? (
        <>
          <span className="message-image-hint">{error}</span>
          <button
            type="button"
            className="ui-btn ui-btn--subtle ui-btn--xs"
            onClick={() => retry((value) => value + 1)}
          >
            重试
          </button>
        </>
      ) : loading ? (
        <span className="message-image-hint">正在读取图片…</span>
      ) : (
        !hasLoader && (
          <span className="message-image-hint">当前视图无法加载图片</span>
        )
      )}
    </span>
  );
  return (
    <>
      {state.url ? (
        <button
          ref={(element) => {
            target.current = element;
          }}
          type="button"
          className="message-image-button"
          aria-label={`放大图片 ${name}`}
          onClick={(event) => {
            event.preventDefault();
            event.stopPropagation();
            preview.show();
          }}
        >
          <img
            className="message-image"
            src={state.url}
            alt={alt}
            title={path}
            onError={onError}
          />
        </button>
      ) : (
        <span
          ref={(element) => {
            target.current = element;
          }}
          tabIndex={-1}
        >
          {placeholder}
        </span>
      )}
      {/* Keep the selected logical owner registered during async reloads;
          unviewed lazy images still join only after loading. */}
      {(state.url || preview.open) && (
        <ImagePreview
          preview={preview}
          name={name}
          title={path}
          payload={payload}
        >
          {state.url ? (
            <img src={state.url} alt={name} onError={onError} />
          ) : (
            placeholder
          )}
        </ImagePreview>
      )}
    </>
  );
}

/**
 * react-markdown percent-encodes image targets during mdast→hast conversion
 * (`/tmp/二维码.png` arrives as `/tmp/%E4%BA%8C%E7%BB%B4%E7%A0%81.png`), while
 * the host path resolvers expect literal filesystem characters. Decode at the
 * local-image boundary; invalid sequences and NUL results keep the raw form,
 * which the server-side path validation then rejects.
 */
function decodeLocalTarget(path: string): string {
  try {
    const decoded = decodeURIComponent(path);
    return decoded.includes("\0") ? path : decoded;
  } catch {
    return path;
  }
}

/**
 * Markdown image targets: http(s) and other non-path targets keep the default
 * img element (the CSP only admits favicon hosts, so remote images keep the
 * pre-existing broken rendering — unchanged here); local paths auto-load in
 * place — project paths through the bounded project reader, absolute paths
 * through the display-only message-image reader.
 */
export function markdownImageTarget(src?: string) {
  const reference = src ? classifyLinkHref(src) : ({ kind: "text" } as const);
  if (reference.kind !== "projectPath" && reference.kind !== "externalPath")
    return { kind: "plain" } as const;
  const path = decodeLocalTarget(reference.path);
  if (reference.kind === "externalPath") {
    // The display-only reader reads concrete files: home-relative paths
    // never resolve (absolute paths only) and directories carry no raster
    // payload, so both render an explanation instead of a doomed request.
    if (!path.startsWith("/"))
      return {
        kind: "unavailable",
        path,
        hint: "需要使用绝对路径才能加载",
      } as const;
    if (path.endsWith("/"))
      return {
        kind: "unavailable",
        path,
        hint: "目录不能作为图片预览",
      } as const;
  }
  return {
    kind: "local",
    path,
    granted: reference.kind === "projectPath",
  } as const;
}

export function MarkdownImage({
  src,
  alt,
  node,
}: { src?: string; alt?: string } & ExtraProps) {
  const target = markdownImageTarget(src);
  if (target.kind === "plain") return <img src={src} alt={alt} />;
  if (target.kind === "unavailable")
    return <UnavailableImage path={target.path} hint={target.hint} />;
  return (
    <MessageLocalImage
      path={target.path}
      alt={alt ?? ""}
      granted={target.granted}
      imageKey={JSON.stringify([
        "markdown",
        target.path,
        node?.position?.start.offset,
      ])}
    />
  );
}
