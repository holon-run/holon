import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { LoaderCircle } from "lucide-react";

import { Button } from "../../components/ui/Button";
import type { TurnContentDeletion, TurnContentDeletionPreview } from "@holon/conversation-sdk";

export interface TurnDeleteDialogProps {
  /** The turn whose content is about to be deleted. */
  turn: { readonly turnId: string; readonly turnIndex: number };
  onPreview: (turnId: string) => Promise<TurnContentDeletionPreview | null>;
  onDelete: (turnId: string, expectedRevision: number) => Promise<TurnContentDeletion | null>;
  onClose: () => void;
}

type PreviewState =
  | { kind: "loading" }
  | { kind: "ready"; preview: TurnContentDeletionPreview }
  | { kind: "error"; message: string };

/**
 * Confirmation flow for `DELETE /turns/{id}/content`: the runtime's
 * deletion-preview defines the impact scope before anything is deleted, and
 * the stored `revision` makes the deletion fail closed on drift.
 */
export function TurnDeleteDialog({ turn, onPreview, onDelete, onClose }: TurnDeleteDialogProps) {
  const { t } = useTranslation();
  const [previewState, setPreviewState] = useState<PreviewState>({ kind: "loading" });
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | undefined>();

  useEffect(() => {
    let cancelled = false;
    setPreviewState({ kind: "loading" });
    onPreview(turn.turnId).then((preview) => {
      if (cancelled) return;
      setPreviewState(preview === null
        ? { kind: "error", message: t("agentPage.turnDeleteUnavailable") }
        : { kind: "ready", preview });
    }).catch((error: unknown) => {
      if (cancelled) return;
      setPreviewState({ kind: "error", message: turnDeletionErrorMessage(error) });
    });
    return () => { cancelled = true; };
  }, [turn.turnId, onPreview, t]);

  const preview = previewState.kind === "ready" ? previewState.preview : null;

  const confirmDeletion = async () => {
    if (previewState.kind !== "ready") return;
    setDeleting(true);
    setDeleteError(undefined);
    try {
      const result = await onDelete(turn.turnId, previewState.preview.revision);
      if (result === null) {
        setDeleteError(t("agentPage.turnDeleteUnavailable"));
      } else {
        onClose();
      }
    } catch (error: unknown) {
      setDeleteError(turnDeletionErrorMessage(error));
    } finally {
      setDeleting(false);
    }
  };

  return (
    <div className="modal-overlay" role="presentation" onClick={deleting ? undefined : onClose}>
      <div className="modal-card turn-delete-dialog" role="dialog" aria-modal="true"
        aria-labelledby="turn-delete-dialog-title"
        onClick={(event) => event.stopPropagation()}>
        <div className="modal-head">
          <strong id="turn-delete-dialog-title">{t("agentPage.turnDeleteTitle")}</strong>
        </div>
        <div className="modal-body">
          {previewState.kind === "loading" ? (
            <p className="turn-delete-status" role="status">
              <LoaderCircle size={14} className="is-spinning" aria-hidden="true" />
              {t("agentPage.turnDeletePreviewLoading")}
            </p>
          ) : null}
          {previewState.kind === "error" ? (
            <p className="turn-delete-error" role="alert">{previewState.message}</p>
          ) : null}
          {preview !== null ? (
            preview.already_deleted ? (
              <p>{t("agentPage.turnDeleteAlreadyDeleted")}</p>
            ) : (
              <>
                <p>{t("agentPage.turnDeleteImpact", {
                  index: turn.turnIndex,
                  inputs: preview.input_count,
                  briefs: preview.brief_count,
                  tools: preview.tool_execution_count,
                  transcripts: preview.transcript_count,
                })}</p>
                {preview.derived_handling.length > 0 ? (
                  <ul className="turn-delete-derived">
                    {preview.derived_handling.map((note) => <li key={note}>{note}</li>)}
                  </ul>
                ) : null}
                <p className="turn-delete-preserved" role="note">{t("agentPage.turnDeletePreserved")}</p>
              </>
            )
          ) : null}
          {deleteError ? <p className="turn-delete-error" role="alert">{deleteError}</p> : null}
          <div className="turn-delete-actions">
            <Button type="button" size="sm" variant="secondary" disabled={deleting} onClick={onClose}>
              {t("common.cancel")}
            </Button>
            <Button type="button" size="sm" disabled={deleting || preview === null || preview.already_deleted}
              onClick={() => void confirmDeletion()}>
              {deleting ? t("agentPage.turnDeleteBusy") : t("agentPage.turnDeleteConfirm")}
            </Button>
          </div>
        </div>
      </div>
    </div>
  );
}

/** Typed 4XX conflict bodies carry a readable message; keep it verbatim. */
export function turnDeletionErrorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
