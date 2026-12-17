//! The document extraction eval (`docs/examples/document-extraction-eval.rt`),
//! compiled and run as written: each document read by a real
//! `ai-tools/analyze-document` over a fake provider, its bytes filled into the
//! request by the host from a fake blob store, and every field scored.

use super::*;
use runtara_component_host::blob_host::{BlobContext, BlobHost};
use runtara_workflow_api::{
    ApiError, BlobFromHttpRequest, BlobFromHttpResponse, BlobFromS3Request, BlobToHttpRequest,
    BlobToHttpResponse, BlobToS3Request, BlobToS3Response, WireBlobRef,
};

const EVAL: &str = include_str!("../../../../docs/examples/document-extraction-eval.rt");

/// Every blob is the same small PDF.
struct Pdfs;

#[async_trait::async_trait]
impl BlobHost for Pdfs {
    async fn meta(&self, _: &BlobContext, _: &str) -> Result<WireBlobRef, ApiError> {
        unreachable!()
    }
    async fn from_http(
        &self,
        _: &BlobContext,
        _: BlobFromHttpRequest,
    ) -> Result<BlobFromHttpResponse, ApiError> {
        unreachable!()
    }
    async fn to_http(
        &self,
        _: &BlobContext,
        _: &str,
        _: BlobToHttpRequest,
    ) -> Result<BlobToHttpResponse, ApiError> {
        unreachable!()
    }
    async fn from_s3(
        &self,
        _: &BlobContext,
        _: BlobFromS3Request,
    ) -> Result<WireBlobRef, ApiError> {
        unreachable!()
    }
    async fn to_s3(
        &self,
        _: &BlobContext,
        _: &str,
        _: BlobToS3Request,
    ) -> Result<BlobToS3Response, ApiError> {
        unreachable!()
    }
    async fn put(
        &self,
        _: &BlobContext,
        _: String,
        _: Option<String>,
        _: bytes::Bytes,
    ) -> Result<WireBlobRef, ApiError> {
        unreachable!()
    }
    async fn read(&self, _: &BlobContext, _: &str, _: u64) -> Result<bytes::Bytes, ApiError> {
        Ok(bytes::Bytes::from_static(b"%PDF"))
    }
}

fn invoice(id: &str) -> Value {
    json!({"$runtaraBlob": id, "filename": "invoice.pdf", "contentType": "application/pdf", "sizeBytes": 4})
}

/// Two invoices, each read by the model and scored field by field: the
/// second expects a total the model did not give.
#[test]
fn the_eval_scores_each_field_of_each_document() {
    let provider = Arc::new(Provider::default());
    let executor = executor();
    executor
        .set_blobs(Arc::new(Pdfs))
        .expect("the blob host is set once");
    let harness = Harness::with(executor, provider.clone(), Arc::new(Service::default()));
    let built = harness.build(EVAL);
    *provider.answers.lock().unwrap() = [
        openai_answer(r#"{"invoice_number": "4711", "total": 42}"#),
        openai_answer(r#"{"invoice_number": "4711", "total": 42}"#),
    ]
    .into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(
        &built,
        &host,
        wrapped_input(json!({
            "llm": "openai_api_key:test",
            "model": "model-a",
            "prompt": "Extract the invoice number and total.",
            "outputSchema": {"type": "object",
                             "properties": {"invoice_number": {"type": "string"}, "total": {"type": "number"}},
                             "required": ["invoice_number", "total"]},
            "cases": [
                {"document": invoice("blob_1"), "expected": {"invoice_number": "4711", "total": 42}},
                {"document": invoice("blob_2"), "expected": {"invoice_number": "4711", "total": 43}}
            ]
        })),
    ));
    assert_eq!(output["cases"], 2);
    assert_eq!(output["fields"], 4);
    assert_eq!(output["correct"], 3);
    assert_eq!(output["accuracy"], 0.75);
    assert_eq!(output["failed"], 0);

    // The provider got each document's bytes, filled in by the host.
    let asked = provider.requests.lock().unwrap()[0].to_string();
    assert!(
        asked.contains("data:application/pdf;base64,JVBERg=="),
        "{asked}"
    );
}
