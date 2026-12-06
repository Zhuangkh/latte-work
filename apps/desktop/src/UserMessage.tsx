import { ImageGalleryBoundary } from "./ImageGallery";
import {
  CopyButton,
  UserInlineReferenceChip,
  UserMessageMarkdown,
  hasUserMessageMarkdown,
} from "./MessageContent";
import { MessageTimestamp } from "./MessageTimestamp";
import { memo, useMemo } from "react";
import { FileText, Folder } from "lucide-react";
import { AttachmentImage } from "./AttachmentImage";
import { referenceKind } from "./referenceMessage";
import {
  extractForwardedQuotes,
  userMessageContent,
  type ForwardedQuoteSource,
} from "./annotations";
import { AnnotationSummary, ForwardedQuoteSummary } from "./AnnotationUI";

export const UserMessage = memo(function UserMessage({
  text,
  at,
  hostId = "local",
  projectId,
  projectPath,
  sessionId,
  connected = false,
  active = true,
  quoteSource,
}: {
  text: string;
  at: number;
  hostId?: string;
  projectId?: string;
  projectPath?: string;
  sessionId?: string;
  connected?: boolean;
  active?: boolean;
  quoteSource?: ForwardedQuoteSource;
}) {
  const content = useMemo(() => {
    const parsed = userMessageContent(text);
    if (!quoteSource) {
      return { ...parsed, quotes: [] as string[] };
    }
    const forwarded = extractForwardedQuotes(
      parsed.text,
      parsed.references,
      parsed.forwardedQuoteManifest,
    );
    return {
      ...parsed,
      text: forwarded.text,
      references: forwarded.references,
      quotes: forwarded.quotes,
    };
  }, [text, quoteSource]);
  const { inlineReferences, blockReferences } = useMemo(() => {
    const inline = content.references.filter(
      (ref) => ref.inlineOffset !== undefined && !ref.attachmentKind,
    );
    const block = content.references.filter(
      (ref) => ref.inlineOffset === undefined || !!ref.attachmentKind,
    );
    return { inlineReferences: inline, blockReferences: block };
  }, [content.references]);
  const renderRich = useMemo(
    () => inlineReferences.length > 0 || hasUserMessageMarkdown(content.text),
    [content.text, inlineReferences.length],
  );
  return (
    <ImageGalleryBoundary>
      <div className="user-message-group">
        {(content.quotes.length > 0 || content.annotations.length > 0) && (
          <div className="user-message-chips">
            {quoteSource && content.quotes.length > 0 && (
              <ForwardedQuoteSummary
                quotes={content.quotes}
                source={quoteSource}
                active={active}
              />
            )}
            <AnnotationSummary entries={content.annotations} active={active} />
          </div>
        )}
        {blockReferences.length > 0 && (
          <div className="user-message-attachments" aria-label="消息附件">
            {blockReferences.map((reference, index) =>
              !reference.directory && referenceKind(reference) === "image" ? (
                <AttachmentImage
                  key={`${reference.path}:${index}`}
                  reference={reference}
                  variant="thumbnail"
                  hostId={hostId}
                  projectId={projectId}
                  projectPath={projectPath}
                  sessionId={sessionId}
                  connected={connected}
                  active={active}
                />
              ) : reference.sessionRef ? (
                <UserInlineReferenceChip
                  key={`${reference.path}:${index}`}
                  reference={reference}
                  currentHostId={hostId}
                />
              ) : (
                <span
                  key={`${reference.path}:${index}`}
                  className="user-file-reference"
                  title={reference.path}
                >
                  {reference.directory ? (
                    <Folder size={16} />
                  ) : (
                    <FileText size={16} />
                  )}
                  <span>{reference.name}</span>
                </span>
              ),
            )}
          </div>
        )}
        {(content.text || inlineReferences.length > 0) &&
          (renderRich ? (
            <div className="user-message markdown user-message-markdown">
              <UserMessageMarkdown
                text={content.text}
                inlineReferences={inlineReferences}
                renderInlineReference={(reference) =>
                  !reference.directory &&
                  referenceKind(reference) === "image" ? (
                    <span
                      className="composer-inline-reference user-inline-reference"
                      title={reference.path}
                    >
                      <small>引用</small>
                      <span className="composer-inline-image">
                        <AttachmentImage
                          reference={reference}
                          variant="chip"
                          hostId={hostId}
                          projectId={projectId}
                          projectPath={projectPath}
                          sessionId={sessionId}
                          connected={connected}
                          active={active}
                        />
                      </span>
                    </span>
                  ) : (
                    <UserInlineReferenceChip
                      reference={reference}
                      currentHostId={hostId}
                    />
                  )
                }
              />
            </div>
          ) : (
            <div className="user-message">{content.text}</div>
          ))}
        <div className="user-message-meta">
          <MessageTimestamp at={at} label="发送时间" />
          <CopyButton text={text} label="复制消息" iconOnly />
        </div>
      </div>
    </ImageGalleryBoundary>
  );
});
