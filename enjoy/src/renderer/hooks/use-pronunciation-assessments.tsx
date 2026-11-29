import { useContext } from "react";
import { AppSettingsProviderContext } from "@renderer/context";

export const usePronunciationAssessments = () => {
  const { EnjoyApp } = useContext(AppSettingsProviderContext);

  // Keep the exported name until the form is migrated independently. Nothing
  // blocks up front: without Azure Speech, assess() falls back to the local
  // ASR server and reports its own errors (server down, missing reference).
  const ensureEnjoyAiConfigured = async (): Promise<void> => undefined;

  const createAssessment = async (params: {
    language: string;
    recording: RecordingType;
    reference?: string;
    targetId?: string;
    targetType?: string;
  }) => {
    let recording = params.recording;
    if (!recording && params.targetId && params.targetType) {
      recording = await EnjoyApp.recordings.findOne({ targetId: params.targetId });
    }
    if (!recording) throw new Error("Recording is required for assessment.");
    return EnjoyApp.pronunciationAssessments.assess({
      recordingId: recording.id,
      language: params.language || recording.language,
      reference: params.reference || recording.referenceText,
    });
  };

  return { createAssessment, ensureEnjoyAiConfigured };
};
